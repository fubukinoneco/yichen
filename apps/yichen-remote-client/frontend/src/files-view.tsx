import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, ChevronRight, Download, File, Folder, Play, RefreshCw, Upload } from "lucide-react";
import type { LocalFileEntryView, LocalFileListPage, LocalFilePublishedEntriesPage, LocalFilePublishedEntry, WorkspaceComponentSlot } from "../../../../.tmp/yichen-contracts/index.js";
import { canonicalMediaCandidates, canonicalMediaLaunch, recordFilePageLocators, type CanonicalMediaLaunch, type FilePageLocator } from "./files-canonical-media.js";
import { createFileTransferPort, type FileTransferPort } from "./file-transfer-port.js";
import { appendDirectoryPage, fileSize, publishedEntryKey } from "./file-transfer-view-model.js";
import { native, errorText, type Selection } from "./native.js";
import { selectionKey, type SessionMutationIntents } from "./session-mutations.js";
import { useMutationSnapshot } from "./mutation-intents.js";
import { originalFileDownload, originalFileUpload, type FileBytesPort } from "./file-bytes-port.js";
import { createLocalFilePickerPort } from "./local-file-picker-port.js";
import { ScopeFence } from "./scope-fence.mjs";
import "./file-transfer-views.css";

export function FilesView({ selection, connected, owner, bytes, pickerRuntime, runtime, components = [], openCanonicalMedia }: {
  selection: Selection; connected: boolean; owner: SessionMutationIntents; bytes?: FileBytesPort;
  components?: readonly WorkspaceComponentSlot[]; openCanonicalMedia?: (launch: CanonicalMediaLaunch) => void;
  pickerRuntime?: ReturnType<typeof createLocalFilePickerPort>; runtime?: FileTransferPort;
}) {
  const scope = selectionKey(selection);
  const port = useMemo(() => runtime ?? createFileTransferPort(selection, native), [scope, runtime]);
  const fence = useMemo(() => new ScopeFence(), [port]);
  const picker = useMemo(() => bytes ? pickerRuntime ?? createLocalFilePickerPort(selection, native) : undefined, [scope, Boolean(bytes), pickerRuntime]);
  const operations = useMutationSnapshot(owner, scope);
  const connectedRef = useRef(connected);
  const alive = useRef(false), pickerPending = useRef(false), pickGeneration = useRef(0);
  connectedRef.current = connected;
  const [roots, setRoots] = useState<LocalFilePublishedEntriesPage>();
  const [path, setPath] = useState<LocalFileEntryView[]>([]);
  const [page, setPage] = useState<LocalFileListPage>();
  const [locators, setLocators] = useState<Readonly<Record<string, FilePageLocator>>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [picking, setPicking] = useState(false);
  const directory = path.at(-1);

  async function chooseFile(entry?: LocalFileEntryView) {
    if (!connectedRef.current || !bytes || !picker || pickerPending.current) return;
    const parent = directory;
    if (entry ? entry.kind !== "file" || !entry.allowed_actions.includes("download") || entry.byte_length === null
      : !parent?.allowed_actions.includes("create_file")) return;
    pickerPending.current = true; setPicking(true); setError(undefined);
    const current = pickGeneration.current;
    try {
      const choice = await picker.pick(entry ? "download_destination" : "upload_source");
      if (!alive.current || !connectedRef.current || current !== pickGeneration.current || !choice) return;
      if (entry) {
        const execute = originalFileDownload(bytes, { workspace_id: selection.workspace_id, entry_ref: entry.entry_ref,
          expected_revision: entry.revision, expected_total_bytes: entry.byte_length!, destination_item_ref: choice.reference, name: choice.displayName });
        owner.submit(scope, "files", `下载 ${entry.display_name} → ${choice.displayName}`, execute);
      } else {
        const execute = originalFileUpload(bytes, { workspace_id: selection.workspace_id, picker_item_ref: choice.reference,
          parent_ref: parent!.entry_ref, name: choice.displayName });
        owner.submit(scope, "files", `上传 ${choice.displayName} → ${parent!.display_name}`, execute);
      }
    } catch (error) { if (alive.current && current === pickGeneration.current) setError(fileOperationError(error)); }
    finally { pickerPending.current = false; if (alive.current) setPicking(false); }
  }

  async function loadRoots(more = false) {
    if (!connectedRef.current) return;
    fence.retire(); const current = fence.capture(); const previous = roots;
    setBusy(true); setError(undefined); setPath([]); setPage(undefined); setLocators({}); if (!more) setRoots(undefined);
    try {
      const result = await port.publishedEntries({ after: more ? previous?.next_after ?? null : null, page_size: 64 });
      if (current()) setRoots({ ...result, entries: more ? [...new Map([...(previous?.entries ?? []), ...result.entries].map((entry) => [publishedEntryKey(entry), entry])).values()] : result.entries });
    } catch (error) { if (current()) { setRoots(undefined); setError(errorText(error)); } }
    finally { if (current()) setBusy(false); }
  }
  async function loadDirectory(nextPath: LocalFileEntryView[], more = false) {
    const directory = nextPath.at(-1);
    if (!directory || !connectedRef.current || !directory.allowed_actions.includes("list")) return;
    fence.retire(); const current = fence.capture(); const previous = page;
    setBusy(true); setError(undefined); setPath(nextPath); if (!more) { setPage(undefined); setLocators({}); }
    try {
      const cursor = more ? previous?.next_cursor ?? null : null;
      const result = await port.list({ directory_ref: directory.entry_ref, cursor, page_size: 64 });
      if (result.directory_ref !== directory.entry_ref) throw "remote.resource_response_binding_invalid";
      if (current()) {
        const merged = more && previous ? appendDirectoryPage(previous, result) : result;
        setPage(merged);
        setLocators((old) => recordFilePageLocators(more ? old : {}, result, cursor));
      }
    } catch (error) { if (current()) { setPage(undefined); setLocators({}); setError(errorText(error)); } }
    finally { if (current()) setBusy(false); }
  }
  async function enterRoot(root: LocalFilePublishedEntry) {
    if (!connectedRef.current || root.availability === "unavailable") return;
    fence.retire(); const current = fence.capture();
    setBusy(true); setError(undefined); setPage(undefined); setPath([]);
    try {
      const directory = await port.enterPublishedEntry(root.selector);
      if (!current()) return;
      if (directory.kind !== "directory" || !directory.allowed_actions.includes("list")) throw "local_files.denied";
      await loadDirectory([directory]);
    } catch (error) { if (current()) setError(errorText(error)); }
    finally { if (current()) setBusy(false); }
  }
  useEffect(() => {
    alive.current = true;
    pickGeneration.current += 1;
    fence.retire(); setRoots(undefined); setPage(undefined); setLocators({}); setPath([]); setError(undefined); setBusy(false);
    if (connected) void loadRoots();
    return () => { alive.current = false; fence.retire(); };
  }, [port, connected]);
  useEffect(() => () => port.dispose(), [port]);
  useEffect(() => () => { void picker?.dispose().catch(() => {}); }, [picker]);
  useEffect(() => {
    if (operations.commitRevision > 0 && connectedRef.current) void (path.length ? loadDirectory(path) : loadRoots());
  }, [operations.commitRevision]);

  return <main className="files-view" aria-busy={busy}>
    <header className="section-heading"><h1>文件</h1><button type="button" aria-label="刷新文件" title="刷新文件" disabled={busy || !connected}
      onClick={() => void (path.length ? loadDirectory(path) : loadRoots())}><RefreshCw size={16} /></button></header>
    {!connected ? <p role="status" className="empty-state">来源未连接。重新连接后可读取文件。</p> : <>
      <nav className="file-breadcrumbs" aria-label="文件位置"><button type="button" disabled={busy} onClick={() => void loadRoots()}>共享文件</button>
        {path.map((entry, index) => <span key={entry.entry_ref}><ChevronRight size={14} /><button type="button" disabled={busy}
          aria-current={index === path.length - 1 ? "page" : undefined} onClick={() => void loadDirectory(path.slice(0, index + 1))}>{entry.display_name}</button></span>)}</nav>
      {path.length > 0 && <div className="command-row file-command-row"><button type="button" disabled={busy || picking} onClick={() => void (path.length > 1 ? loadDirectory(path.slice(0, -1)) : loadRoots())}><ArrowLeft size={16} />上一级</button>
        {bytes && directory?.allowed_actions.includes("create_file") && <button type="button" disabled={busy || picking} onClick={() => void chooseFile()}><Upload size={16} />上传文件</button>}</div>}
      {error && <p role="alert" className="error">{error}</p>}
      {busy && <p role="status" className="file-read-status">正在读取</p>}
      {picking && <p role="status" className="file-read-status">正在选择文件</p>}
      {!path.length ? <section className="published-files" aria-label="授权共享目录">
        {roots?.entries.map((root) => <button type="button" key={publishedEntryKey(root)} disabled={busy || root.availability === "unavailable"} onClick={() => void enterRoot(root)}>
          <Folder size={18} /><span>{root.display_name}</span><small>{root.availability === "unavailable" ? "暂不可用" : root.availability === "unchecked" ? "待读取" : "目录"}</small><ChevronRight size={16} /></button>)}
        {!busy && roots && !roots.entries.length && !error && <p className="empty-state">暂无授权共享目录。</p>}
        {roots?.next_after && <button type="button" disabled={busy} onClick={() => void loadRoots(true)}>读取更多目录</button>}
      </section> : <>
        <FileEntries entries={page?.entries ?? []} busy={busy || picking} open={(entry) => void loadDirectory([...path, entry])}
          download={bytes ? (entry) => void chooseFile(entry) : undefined}
          canonicalCandidates={(entry) => locators[entry.entry_ref] ? canonicalMediaCandidates(entry, components, Boolean(bytes && openCanonicalMedia)) : []}
          openCanonical={(entry, candidate) => { const locator = locators[entry.entry_ref]; if (locator) openCanonicalMedia?.(canonicalMediaLaunch(entry, locator, candidate)); }} />
        {!busy && page && !page.entries.length && <p className="empty-state">此目录暂无可见文件。</p>}
        {page?.next_cursor && <button type="button" disabled={busy} onClick={() => void loadDirectory(path, true)}>读取更多文件</button>}
      </>}
      {!bytes && <p className="file-availability" role="status">此平台当前不能上传或下载文件。</p>}
    </>}
    <section className="mutation-intents" aria-label="文件操作状态">{operations.items.filter((item) => item.category === "files").map((item) =>
      <div className="mutation-item" key={item.id}><p>{item.label}</p><span role={item.status === "sending" ? "status" : undefined}>
        {item.status === "sending" ? "正在处理文件操作。" : item.status === "unknown" ? `原操作尚未完成。${fileOperationError(item.error)}` : fileOperationError(item.error)}</span>
        {item.status !== "sending" && <div className="command-row">{item.status !== "conflict" && !fileRetryForbidden(item.error) && <button type="button" disabled={!connected || !bytes}
          onClick={() => owner.retry(scope, item.id)}><RefreshCw size={15} />重试原任务</button>}
          <button type="button" title="只移除本地待办，不取消传输任务" onClick={() => owner.dismiss(scope, item.id)}>移除待办</button></div>}</div>)}</section>
  </main>;
}

export function FileEntries({ entries, busy, open, download, canonicalCandidates, openCanonical }: {
  entries: readonly LocalFileEntryView[]; busy: boolean; open: (entry: LocalFileEntryView) => void; download?: (entry: LocalFileEntryView) => void;
  canonicalCandidates?: (entry: LocalFileEntryView) => ReturnType<typeof canonicalMediaCandidates>;
  openCanonical?: (entry: LocalFileEntryView, candidate: ReturnType<typeof canonicalMediaCandidates>[number]) => void;
}) {
  return <div className="file-table-scroll"><table className="file-table"><thead><tr><th scope="col">名称</th><th scope="col">类型</th><th scope="col">大小</th>{download && <th scope="col">操作</th>}</tr></thead>
    <tbody>{entries.map((entry) => <tr key={entry.entry_ref}><td>{entry.kind === "directory" ? <button type="button" disabled={busy || !entry.allowed_actions.includes("list")} onClick={() => open(entry)}><Folder size={17} /><span>{entry.display_name}</span></button>
      : <span className="file-name"><File size={17} /><span>{entry.display_name}</span></span>}</td><td>{entry.kind === "directory" ? "目录" : "文件"}</td><td>{entry.kind === "directory" ? "" : fileSize(entry.byte_length)}</td>
      {download && <td><div className="command-row">{entry.kind === "file" && entry.allowed_actions.includes("download") && entry.byte_length !== null && <button type="button" disabled={busy}
        aria-label={`下载 ${entry.display_name}`} title={`下载 ${entry.display_name}`} onClick={() => download(entry)}><Download size={16} /></button>}
        {openCanonical && canonicalCandidates?.(entry).map((candidate) => <button type="button" key={candidate.kind} disabled={busy} onClick={() => openCanonical(entry, candidate)}
          title={candidate.kind === "audio" ? "下载后打开音乐" : "下载后打开视频"}><Play size={16} />{candidate.kind === "audio" ? "下载后打开音乐" : "下载后打开视频"}</button>)}</div></td>}</tr>)}</tbody></table></div>;
}

function fileOperationError(error: unknown): string {
  if (error === "client.native_files_unsupported") return "此平台当前不能上传或下载文件。";
  if (error === "client.selection_invalid") return "文件选择已失效，请重新选择。";
  if (error === "client.selection_expired") return "原文件选择已过期，请先查询原任务，再决定是否新建操作。";
  if (error === "client.selection_unavailable") return "本机文件选择不可用，请检查文件和系统选择器。";
  if (error === "transfer.conflict") return "目标文件已存在或原任务内容冲突，请查询原任务；新下载可选择另一个文件名。";
  if (error === "transfer.paused") return "任务已暂停，可显式重试原任务。";
  if (error === "transfer.storage_unavailable") return "本机保存暂不可用，请查询原任务后重试。";
  if (error === "transfer.integrity") return "文件校验或回执不匹配，请查询原任务。";
  if (error === "transfer.limited") return "当前传输名额已满，请稍后重试原任务。";
  if (error === "remote.timeout") return "请求超时，请查询原任务或重试原操作。";
  return errorText(error);
}

function fileRetryForbidden(error: unknown): boolean {
  return error === "transfer.conflict" || error === "transfer.revoked" || error === "transfer.expired"
    || error === "transfer.denied" || error === "transfer.integrity" || error === "transfer.invalid_request" || error === "transfer.invalid_state"
    || error === "client.selection_invalid" || error === "client.selection_expired" || error === "client.selection_unavailable" || error === "client.native_files_unsupported"
    || error === "remote.request_context_changed" || error === "remote.idempotency_conflict";
}
