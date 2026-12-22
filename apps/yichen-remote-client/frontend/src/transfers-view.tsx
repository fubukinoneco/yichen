import { useEffect, useMemo, useRef, useState } from "react";
import { RefreshCw, X } from "lucide-react";
import type { TransferTaskStatus, WorkspaceTransferTaskView } from "../../../../.tmp/yichen-contracts/index.js";
import { createFileTransferPort, type FileTransferPort } from "./file-transfer-port.js";
import { appendTransferRows, fileSize, transferRowKey, transferStateLabels } from "./file-transfer-view-model.js";
import { native, errorText, type Selection } from "./native.js";
import { selectionKey } from "./session-mutations.js";
import { mergeTransferPage, mergeTransferRow } from "../../../yichen-desktop-ui/src/platform/transfer-projection.js";
import "./file-transfer-views.css";

export function TransfersView({ selection, connected, runtime }: { selection: Selection; connected: boolean; runtime?: FileTransferPort }) {
  const scope = selectionKey(selection);
  const port = useMemo(() => runtime ?? createFileTransferPort(selection, native), [scope, runtime]);
  const alive = useRef(false), queueFlight = useRef<symbol | null>(null), generation = useRef(0), pageCount = useRef(1);
  const [tasks, setTasks] = useState<TransferTaskStatus[]>([]);
  const [nextSequence, setNextSequence] = useState<number | null>(null);
  const [details, setDetails] = useState<Record<string, WorkspaceTransferTaskView>>({});
  const [busyRows, setBusyRows] = useState<ReadonlySet<string>>(new Set());
  const busyRowsRef = useRef(new Map<string, symbol>());
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string>();
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({});

  async function refresh(more = false) {
    if (!alive.current || !connected || queueFlight.current !== null) return;
    const ticket = Symbol("transfer queue"), source = generation.current;
    queueFlight.current = ticket; setBusy(true);
    const current = () => alive.current && source === generation.current && queueFlight.current === ticket;
    try {
      let rows: TransferTaskStatus[] = [], cursor: number | null = 0;
      const count = pageCount.current + (more ? 1 : 0);
      for (let index = 0; index < count && cursor !== null; index += 1) {
        const page = await port.queue(cursor, 32);
        if (!current()) return;
        rows = appendTransferRows(rows, page.tasks);
        if (page.next_sequence !== null && page.next_sequence <= cursor) throw "remote.response_binding_invalid";
        cursor = page.next_sequence;
      }
      if (!current()) return;
      if (more) pageCount.current = count;
      setTasks((previous) => mergeTransferPage(previous, rows, false)); setNextSequence(cursor); setLoaded(true); setError(undefined);
      setDetails((previous) => Object.fromEntries(rows.flatMap((task) => {
        const key = transferRowKey(task.identity), detail = previous[key];
        return detail && detail.task.revision >= task.revision ? [[key, detail]] : [];
      })));
    } catch (error) {
      if (current()) { setTasks([]); setDetails({}); setNextSequence(null); setError(errorText(error)); }
    } finally {
      if (current()) { queueFlight.current = null; setBusy(false); }
    }
  }
  async function taskAction(task: TransferTaskStatus, cancel: boolean) {
    const key = transferRowKey(task.identity);
    if (!alive.current || !connected || busyRowsRef.current.has(key)) return;
    const ticket = Symbol("transfer action"), source = generation.current;
    busyRowsRef.current.set(key, ticket); setBusyRows(new Set(busyRowsRef.current.keys()));
    const current = () => alive.current && source === generation.current && busyRowsRef.current.get(key) === ticket;
    setRowErrors((previous) => { const next = { ...previous }; delete next[key]; return next; });
    try {
      // The original task is queried before cancellation; an unknown reply is never resubmitted.
      let view = await port.query(task.identity);
      if (!current()) return;
      if (cancel) view = await port.cancelDownload(view);
      if (!current()) return;
      setDetails((previous) => previous[key] && previous[key].task.revision > view.task.revision ? previous : { ...previous, [key]: view });
      setTasks((previous) => previous.map((row) => transferRowKey(row.identity) === key ? mergeTransferRow(row, view.task) : row));
    } catch (error) { if (current()) setRowErrors((previous) => ({ ...previous, [key]: errorText(error) })); }
    finally {
      if (current()) { busyRowsRef.current.delete(key); setBusyRows(new Set(busyRowsRef.current.keys())); }
    }
  }
  useEffect(() => {
    alive.current = true; generation.current += 1; pageCount.current = 1; queueFlight.current = null; busyRowsRef.current.clear();
    setTasks([]); setDetails({}); setBusyRows(new Set()); setRowErrors({}); setLoaded(false); setError(undefined); setBusy(false); setNextSequence(null);
    if (connected) void refresh();
    const timer = connected ? setInterval(() => void refresh(), 5000) : undefined;
    return () => { alive.current = false; generation.current += 1; if (timer !== undefined) clearInterval(timer); };
  }, [scope, port, connected]);
  useEffect(() => () => port.dispose(), [port]);

  return <main className="transfers-view" aria-busy={busy}>
    <header className="section-heading"><h1>传输</h1><button type="button" aria-label="刷新传输" title="刷新传输" disabled={busy || !connected} onClick={() => void refresh()}><RefreshCw size={16} /></button></header>
    {!connected ? <p role="status" className="empty-state">来源未连接。重新连接后可查询原任务。</p> : <>
      {error && <p role="alert" className="error">{error}</p>}
      {busy && !loaded && <p role="status">正在读取传输</p>}
      <TransferRows tasks={tasks} details={details} busyRows={busyRows} rowErrors={rowErrors} query={(task) => void taskAction(task, false)} cancel={(task) => void taskAction(task, true)} />
      {!busy && loaded && !tasks.length && !error && <p className="empty-state">暂无可见传输任务。</p>}
      {nextSequence !== null && <button type="button" disabled={busy} onClick={() => void refresh(true)}>读取更多任务</button>}
    </>}
  </main>;
}

export function TransferRows({ tasks, details, busyRows, rowErrors, query, cancel }: {
  tasks: readonly TransferTaskStatus[]; details: Readonly<Record<string, WorkspaceTransferTaskView>>; busyRows: ReadonlySet<string>;
  rowErrors: Readonly<Record<string, string>>; query: (task: TransferTaskStatus) => void; cancel: (task: TransferTaskStatus) => void;
}) {
  return <div className="file-table-scroll"><table className="file-table transfer-table"><thead><tr><th scope="col">任务</th><th scope="col">发起人</th><th scope="col">状态</th><th scope="col">已校验 / 总量</th><th scope="col">操作</th></tr></thead><tbody>
    {tasks.map((task) => {
      const key = transferRowKey(task.identity), detail = details[key], busy = busyRows.has(key);
      const completed = task.state === "completed" && detail?.task.revision === task.revision && detail.receipt !== null;
      return <tr key={key}><td><strong>{task.display_name ?? (task.category === "appearance" ? "形象传输" : "文件传输")}</strong><small>{task.direction === "upload" ? "上传" : "下载"}</small></td>
        <td>{task.owner?.display_name ?? "未提供"}</td><td><span>{completed ? "已完成" : transferStateLabels[task.state]}</span>
          {task.error && <small>{errorText(task.error.code)}</small>}{rowErrors[key] && <p role="alert" className="transfer-row-error">{rowErrors[key]}</p>}</td>
        <td><span className="transfer-byte-count">{fileSize(task.verified_bytes)} / {fileSize(task.total_bytes)}</span><progress max={Math.max(1, task.total_bytes)} value={task.verified_bytes} aria-label="已校验传输量" />
          {completed && <small>回执：{fileSize(detail.receipt!.size_bytes)}</small>}</td>
        <td><div className="command-row"><button type="button" disabled={busy} aria-label="查询原任务" title="查询原任务" onClick={() => query(task)}><RefreshCw size={16} /></button>
          {task.can_cancel && task.direction === "download" && <button type="button" disabled={busy} aria-label="取消本人下载" title="取消本人下载" onClick={() => cancel(task)}><X size={16} /></button>}</div></td></tr>;
    })}</tbody></table></div>;
}
