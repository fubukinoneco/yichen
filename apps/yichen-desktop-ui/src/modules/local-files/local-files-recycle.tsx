import { ArchiveRestore, File, Folder, FolderInput, RefreshCw, RotateCcw, Square, Trash2, X } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { LocalFileEntryView } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFileRecycleEntry, LocalFileRecyclePurgeView } from "../../platform/local-files-recycle-runtime.js";
import { LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { fileEffectText, fileErrorText } from "./local-files-presentation.js";
import { fileNameValid } from "./local-files-actions-controller.js";
import type { LocalFilesRecycleController } from "./local-files-recycle-controller.js";

const reasons = { not_empty: "含有未清理的项目", not_found: "项目已不存在", version_changed: "项目已变更",
  read_only: "只读项目未清理", denied: "访问被拒绝", busy: "项目正在使用", unsupported: "不支持的实体", unavailable: "当前不可用" } as const;

export function recyclePurgeText(view: LocalFileRecyclePurgeView): string {
  const { progress, outcome, cancellation_requested } = view.receipt;
  if (outcome === null) return cancellation_requested ? `已请求停止；已清理 ${progress.removed} 项。`
    : progress.inventory_complete ? `正在永久清理：${progress.removed} / ${progress.manifested}` : `正在核对：${progress.manifested} 项`;
  switch (outcome.state) {
    case "completed": return `永久清理完成，共 ${outcome.removed} 项。`;
    case "partial": return `部分完成：已清理 ${outcome.removed} / ${outcome.manifested} 项，${reasons[outcome.reason]}。`;
    case "cancelled": return `已停止后续清理；已清理 ${outcome.removed} 项，已清理部分无法恢复。`;
    case "rejected": return `未执行永久清理：${reasons[outcome.reason]}。`;
    case "reconcile_required": return "永久清理结果待核对，不会重新提交原操作。";
  }
}

export function recyclePurgeConfirmation(entry: LocalFileRecycleEntry) {
  return { title: "永久清理回收项目", summary: entry.name, details: ["永久删除后无法恢复。", `原位置：${entry.original_location}`],
    risk: "destructive" as const, confirmLabel: "永久清理", cancelLabel: "保留" };
}

export async function freshRecycleDestination(destination: LocalFileEntryView,
  resolve: (() => Promise<LocalFileEntryView | null>) | undefined): Promise<LocalFileEntryView | null> {
  const fresh = resolve === undefined ? destination : await resolve();
  if (fresh?.kind !== "directory" || !fresh.allowed_actions.includes("move_rename") ||
    fresh.revision !== destination.revision || (destination.display_selector !== undefined
      ? fresh.display_selector !== destination.display_selector : fresh.entry_ref !== destination.entry_ref)) return null;
  return fresh;
}

export function LocalFilesRecycle({ controller, destination, resolveDestination, location, onClose, onRestored }: Readonly<{
  controller: LocalFilesRecycleController;
  destination: LocalFileEntryView | null;
  resolveDestination?: () => Promise<LocalFileEntryView | null>;
  location: string;
  onClose: () => void;
  onRestored: () => void;
}>) {
  const dialog = useRef<HTMLDialogElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const active = useRef(false);
  const state = useSyncExternalStore(controller.subscribe, controller.snapshot, controller.snapshot);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [purgeTarget, setPurgeTarget] = useState<LocalFileRecycleEntry | null>(null);
  const [alternate, setAlternate] = useState(false);
  const [name, setName] = useState("");
  const [preparing, setPreparing] = useState(false);
  const [preparationError, setPreparationError] = useState<unknown>(null);
  const preparingRef = useRef(false);
  const selected = state.page?.entries.find(entry => entry.recycle_id === selectedId) ?? null;
  const actionDisabled = preparing || state.loading || state.submitting || state.pending !== null || selected?.availability !== "available";
  const targetAvailable = destination?.kind === "directory" && (destination.allowed_actions.includes("move_rename") ||
    destination.display_selector !== undefined && resolveDestination !== undefined);
  const canStop = state.pending?.kind === "purge" && (state.purge === null || state.purge.receipt.outcome === null);

  useEffect(() => {
    active.current = true;
    dialog.current?.showModal();
    close.current?.focus();
    void controller.load();
    return () => { active.current = false; dialog.current?.close(); };
  }, [controller]);
  useEffect(() => { setAlternate(false); setPurgeTarget(null); setName(selected?.name ?? ""); }, [selected?.recycle_id, selected?.revision]);

  async function restore(toCurrent: boolean) {
    if (selected === null || actionDisabled || preparingRef.current || toCurrent && (!targetAvailable || destination === null || !fileNameValid(name))) return;
    preparingRef.current = true;
    setPreparing(true);
    setPreparationError(null);
    try {
      const fresh = toCurrent && destination !== null ? await freshRecycleDestination(destination, resolveDestination) : null;
      if (!active.current) return;
      if (toCurrent && fresh === null) { setPreparationError(new Error("local_files.conflict")); return; }
      const confirmed = await controller.submit(selected, "restore", fresh === null ? undefined : { parent_ref: fresh.entry_ref, name });
      if (confirmed && active.current) { setAlternate(false); onRestored(); }
    } catch (error) { if (active.current) setPreparationError(error); }
    finally { preparingRef.current = false; if (active.current) setPreparing(false); }
  }

  return <dialog ref={dialog} className="local-files-recycle" aria-label="应用回收区"
    onCancel={event => { event.preventDefault(); onClose(); }}>
    <header><h2><ArchiveRestore size={19} />应用回收区</h2><div className="local-files__tools">
      <button type="button" title="刷新回收列表" aria-label="刷新回收列表" disabled={state.loading}
        onClick={() => void controller.load()}><RefreshCw size={17} /></button>
      <button type="button" ref={close} title="关闭应用回收区" aria-label="关闭应用回收区" onClick={onClose}><X size={17} /></button>
    </div></header>
    <div className="local-files-recycle__actions">
      <button type="button" title="恢复到原位置" aria-label="恢复到原位置" disabled={actionDisabled}
        onClick={() => void restore(false)}><RotateCcw size={16} /></button>
      <button type="button" title="恢复到当前目录" aria-label="恢复到当前目录" disabled={actionDisabled || !targetAvailable}
        aria-pressed={alternate} onClick={() => setAlternate(value => !value)}><FolderInput size={16} /></button>
      <button type="button" title="永久清理" aria-label="永久清理" disabled={actionDisabled}
        onClick={() => setPurgeTarget(selected)}><Trash2 size={16} /></button>
      <span>{selected?.name ?? "未选择"}</span>
    </div>
    {alternate && selected !== null ? <form className="local-files__name-editor" onSubmit={event => { event.preventDefault(); void restore(true); }}>
      <span className="local-files__editor-target" title={location}>恢复目标：{location}</span>
      <label>名称<input aria-label="恢复名称" value={name} disabled={actionDisabled} onChange={event => setName(event.currentTarget.value)} /></label>
      <button type="submit" disabled={actionDisabled || !targetAvailable || !fileNameValid(name)}><RotateCcw size={15} />恢复</button>
      <button type="button" title="取消选择新位置" aria-label="取消选择新位置" onClick={() => setAlternate(false)}><X size={15} /></button>
    </form> : null}
    {state.error === null ? null : <p role="alert" className="surface-error">{fileErrorText(state.error)}</p>}
    {preparationError === null ? null : <p role="alert" className="surface-error">{fileErrorText(preparationError)}</p>}
    {state.pending === null ? null : <div className="local-files__pending" role="status"><span>{state.pending.label}：原操作待核对</span>
      <code>{state.pending.operationId}</code><button type="button" disabled={state.querying} onClick={() => void controller.query()}><RefreshCw size={15} />查询原操作</button>
      {!canStop ? null :
        <button type="button" title="停止尚未执行的永久清理" disabled={state.querying || state.purge?.receipt.cancellation_requested === true}
          onClick={() => void controller.cancel()}><Square size={15} />停止后续清理</button>}
    </div>}
    {state.purge === null ? state.effect === null ? null : <p role="status" className="local-files__notice">{fileEffectText(state.effect)}</p>
      : <p role="status" className="local-files__notice">{recyclePurgeText(state.purge)}</p>}
    <div className="local-files-recycle__scroll" aria-busy={state.loading}>
      <table aria-label="回收项目"><thead><tr><th>名称与原位置</th><th>状态</th></tr></thead><tbody>
        {state.page?.entries.map(entry => <tr key={entry.recycle_id} aria-selected={selectedId === entry.recycle_id}>
          <td><label><input type="radio" name="local-file-recycle-selection" aria-label={`选择 ${entry.name}`} checked={selectedId === entry.recycle_id}
            onChange={() => setSelectedId(entry.recycle_id)} />{entry.kind === "directory" ? <Folder size={17} /> : <File size={17} />}
            <span><strong title={entry.name}>{entry.name}</strong><small title={entry.original_location}>{entry.original_location}</small></span></label></td>
          <td>{entry.availability === "available" ? "可恢复" : entry.availability === "unsupported_evidence" ? "缺少恢复凭据" : "当前不可用"}</td>
        </tr>)}</tbody></table>
    </div>
    {state.page?.entries.length === 0 && !state.loading ? <p role="status" className="local-files__empty">应用回收区为空。</p> : null}
    <footer><span>{state.loading ? "正在读取" : `本页 ${state.page?.entries.length ?? 0} 项`}</span>
      <button type="button" disabled={state.loading} onClick={() => void controller.load()}>首页</button>
      <button type="button" disabled={state.loading || state.page?.next_cursor == null} onClick={() => {
        const next = controller.snapshot().page?.next_cursor; if (next != null) void controller.load(next);
      }}>下一页</button></footer>
    {purgeTarget === null ? null : <LocalConfirmationLayer model={recyclePurgeConfirmation(purgeTarget)} busy={false} error={null}
      onCancel={() => setPurgeTarget(null)} onConfirm={() => {
        setPurgeTarget(null); void controller.submit(purgeTarget, "purge");
      }} />}
  </dialog>;
}
