import { Check, ChevronRight, Eye, RefreshCw, Square } from "lucide-react";
import { useEffect, useInsertionEffect, useMemo, useSyncExternalStore } from "react";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import { installComponentStyleSheet } from "../component-style-loader.js";
import { requireStandardLlmWorkbenchTool } from "./llm-workbench.js";
import { ComponentWorkbenchRecovery } from "../component-workbench-recovery.js";
import { standardTaskStateText } from "../jobs/standard-task-labels.js";
import recoveryCssText from "../../tools/standard-tools/llm-workbench-recovery.css?inline";

export function ComponentWorkbenchRecoveryView({ runtime }: Readonly<{ runtime: ComponentAuthorRuntimePort }>) {
  useInsertionEffect(
    () => installComponentStyleSheet("yichen.workbench.task-recovery.v1", recoveryCssText),
    [],
  );
  const lease = useMemo(() => runtime.acquireInstanceResource("workbench.task_recovery.v1", () => {
    const value = new ComponentWorkbenchRecovery(requireStandardLlmWorkbenchTool(runtime), {
      personId: runtime.sourcePersonId, workspaceId: runtime.sourceWorkspaceId,
    });
    return { value, dispose: () => value.dispose() };
  }), [runtime]);
  const recovery = lease.value;
  if (!recovery.matchesSource(runtime.sourcePersonId, runtime.sourceWorkspaceId)) {
    throw new Error("component.workbench_recovery_source_changed");
  }
  const page = useSyncExternalStore(recovery.subscribe, recovery.getSnapshot, recovery.getSnapshot);
  useEffect(() => {
    const detach = recovery.attach();
    return () => { detach(); lease.release(); };
  }, [lease, recovery]);
  return (
    <details className="component-task-recovery">
      <summary>工作台任务{page.phase === "ready" ? ` (${page.rows.length})` : ""}</summary>
      <div className="component-task-recovery__body" aria-busy={page.busy}>
        <header>
          <span>{page.phase === "loading" ? "读取中" : page.phase === "waiting" ? "等待工作台就绪" : "当前恢复页"}</span>
          <div className="component-task-recovery__actions">
            <button type="button" aria-label="刷新任务来源" title="刷新任务来源" disabled={page.busy}
              onClick={() => void recovery.refresh()}><RefreshCw size={15} aria-hidden="true" /></button>
            <button type="button" aria-label="读取下一页" title="读取下一页" disabled={page.busy || page.nextCursor === null}
              onClick={() => void recovery.nextPage()}><ChevronRight size={15} aria-hidden="true" /></button>
          </div>
        </header>
        {page.sourceIncomplete ? <p role="status">来源部分记录未核实</p> : null}
        {page.error !== null ? <p role="alert">{page.error}
          {page.errorCode !== null ? <small>{page.errorCode}</small> : null}
          {page.errorTraceId !== null ? <small>追踪 {page.errorTraceId}</small> : null}
        </p> : null}
        {page.phase === "ready" && page.rows.length === 0 ? <p>本页暂无受理记录</p> : null}
        <ul>
          {page.rows.map((row) => {
            const state = row.task?.terminal_disposition ?? row.task?.lifecycle_state ?? row.admission?.state ?? "unknown";
            const title = row.task?.display.display_title ?? row.admission?.display?.display_title ?? "原任务受理";
            return (
              <li key={row.executionRef}>
                <span><strong>{title}</strong><small>{standardTaskStateText(state)}</small></span>
                <div className="component-task-recovery__actions">
                  <button type="button" aria-label={`查看${title}`} title="查看原任务与报告" disabled={page.busy}
                    onClick={() => void recovery.inspect(row.executionRef)}><Eye size={15} aria-hidden="true" /></button>
                  <button type="button" aria-label={`取消${title}`} title="取消原任务"
                    disabled={page.busy || row.task?.lifecycle_state === "terminal" || row.task?.lifecycle_state === "cancelling"}
                    onClick={() => void recovery.cancel(row.executionRef)}><Square size={14} aria-hidden="true" /></button>
                </div>
              </li>
            );
          })}
        </ul>
        {page.report !== null ? (
          <section aria-label="原任务报告" className="component-task-recovery__report">
            <header><strong>{standardTaskStateText(page.report.terminal_disposition)}</strong>
              <button type="button" aria-label="确认原报告" title="确认原报告" disabled={page.busy}
                onClick={() => void recovery.acknowledge()}><Check size={15} aria-hidden="true" /></button></header>
            <p>{page.report.result_summary}</p>
          </section>
        ) : null}
      </div>
    </details>
  );
}
