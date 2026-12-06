import { Download, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { conversationSessionMutationId } from "../../platform/conversation-session-runtime.js";
import type { InteractiveConversationRef } from "../../platform/interactive-conversation-runtime.js";
import { backupExportUnconfirmed, type InteractiveBackup, type InteractiveBackupPage, type InteractiveInspectorRuntime } from "../../platform/interactive-inspector-runtime.js";
import type { InteractiveBackupExportState, InteractiveSessionState } from "./interactive-session-state.js";

const date = new Intl.DateTimeFormat("zh-CN", { dateStyle: "medium", timeStyle: "short" });
const number = new Intl.NumberFormat("zh-CN");
const visibleLimit = 80;
type Props = Readonly<{ runtime: InteractiveInspectorRuntime; scope: InteractiveConversationRef; state: InteractiveSessionState }>;

export function InteractiveBackups(props: Props) {
  const [open, setOpen] = useState(false);
  return <section className="interactive-inspector__section" aria-label="原文件备份">
    <details open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>原文件备份</summary>
      {open ? <BackupList {...props} /> : null}
    </details>
  </section>;
}

function BackupList({ runtime, scope, state }: Props) {
  const [page, setPage] = useState<InteractiveBackupPage | null>(null);
  const [error, setError] = useState(false);
  const [busy, setBusy] = useState(true);
  const epoch = useRef(0);
  const inFlight = useRef(false);
  const exports = useSyncExternalStore(state.subscribe, () => state.read().backupExports, () => state.read().backupExports);
  const exporting = [...exports.values()].some((item) => item.status === "submitting");

  async function read(before?: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    const request = ++epoch.current;
    setBusy(true);
    setError(false);
    try {
      const value = await runtime.listBackups(scope, before);
      if (epoch.current !== request) return;
      setPage((current) => before === undefined || current === null ? value : { ...value,
        backups: [...current.backups, ...value.backups].slice(-visibleLimit) });
    } catch {
      if (epoch.current === request) { setPage(null); setError(true); }
    } finally {
      if (epoch.current === request) { inFlight.current = false; setBusy(false); }
    }
  }

  useEffect(() => {
    void read();
    return () => { epoch.current += 1; inFlight.current = false; };
  }, [runtime, scope]);

  async function save(backup: InteractiveBackup) {
    const ref = backup.backup_ref;
    const current = state.read().backupExports;
    if (current.get(ref)?.status === "unknown" || [...current.values()].some((item) => item.status === "submitting")) return;
    const request = conversationSessionMutationId();
    const settle = (result: InteractiveBackupExportState) => state.update((draft) => {
      const next = new Map(draft.backupExports);
      next.set(ref, result);
      return { ...draft, backupExports: next };
    });
    settle({ status: "submitting" });
    try {
      const result = await runtime.exportBackup(scope, ref, request);
      settle(result.status === "saved" && result.size_bytes !== backup.size_bytes ? { status: "unknown" } : result);
    } catch (cause) {
      settle({ status: backupExportUnconfirmed(cause) ? "unknown" : "unavailable" });
    }
  }

  return <div className="interactive-backups">
    <button type="button" className="interactive-session__control" disabled={busy || exporting}
      onClick={() => void read()}><RefreshCw size={14} aria-hidden="true" />刷新备份</button>
    {error ? <p role="alert">无法读取当前会话授权范围内的备份。</p> : null}
    {busy ? <p role="status">正在读取备份</p> : null}
    {page !== null && page.backups.length === 0 && page.next_before === null ? <p>没有可导出的备份</p> : null}
    {page !== null && page.backups.length > 0 ? <ul>
      {page.backups.map((backup) => {
        const result = exports.get(backup.backup_ref);
        return <li key={backup.backup_ref}>
          <strong>{backup.relative_file}</strong>
          <small>{date.format(backup.saved_at_unix_ms)} · {number.format(backup.size_bytes)} B</small>
          <button type="button" className="interactive-session__control" disabled={exporting || result?.status === "unknown"}
            onClick={() => void save(backup)}><Download size={14} aria-hidden="true" />另存副本</button>
          {result?.status === "saved" ? <small role="status">已保存 {result.display_name}</small> : null}
          {result?.status === "rejected" ? <small role="status">未保存，请选用未受管理的新文件名。</small> : null}
          {result?.status === "cancelled" ? <small role="status">已取消</small> : null}
          {result?.status === "unavailable" ? <small role="alert">此备份暂不可导出。</small> : null}
          {result?.status === "unknown" ? <small role="alert">导出未确认，请检查所选位置，不要重复导出。</small> : null}
        </li>;
      })}
    </ul> : null}
    {page?.next_before ? <button type="button" className="interactive-session__control" disabled={busy || exporting}
      onClick={() => void read(page.next_before ?? undefined)}>更多备份</button> : null}
  </div>;
}
