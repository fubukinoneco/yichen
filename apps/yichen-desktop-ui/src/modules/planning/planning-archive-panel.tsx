import { RefreshCw, Trash2 } from "lucide-react";
import { useState } from "react";
import type { PlanningItemSummary, PlanningOccurrence, PlanningSchedule } from "../../../../../.tmp/yichen-contracts/index.js";
import { createPlanningMutationId, planningPrecondition, type PlanningReadonly, type PlanningRuntimePort } from "./api.js";
import { addPlanningDays, createPlanningDateFormatter } from "./calendar/dates.js";
import { planningScheduleLabel } from "./calendar/items.js";
import { planningErrorMessage } from "./errors.js";
import { usePlanningList } from "./use-planning-list.js";
import { usePlanningQuery } from "./use-planning-query.js";
import { PlanningResourceMutationFeedback, usePlanningResourceMutation } from "./use-resource-mutation.js";

function historyScheduleLabel(schedule: PlanningReadonly<PlanningSchedule> | null) {
  if (schedule === null) return "未安排";
  const date = schedule.kind === "all_day" ? schedule.start_date : createPlanningDateFormatter(schedule.time_zone)(schedule.start_unix_ms).date;
  return `${date} · ${planningScheduleLabel(schedule)}`;
}

export function PlanningArchivePanel({ runtime, today, timeZone, onSelect }: Readonly<{
  runtime: PlanningRuntimePort; today: string; timeZone: string; onSelect: (id: string) => void;
}>) {
  const [tab, setTab] = useState<"event" | "task">("event");
  const [start, setStart] = useState(`${today.slice(0, 4)}-01-01`);
  const [end, setEnd] = useState(today);
  const items = usePlanningList(runtime, `archive:${tab}`, (cursor) => runtime.itemsList({ page: { cursor, limit: 50 }, filters: {
    kinds: [tab], task_statuses: [], archive: "archived", parent_task_id: null, roots_only: false, undated_only: false,
  } }));
  const range = { start_date: start, end_date: end === "" ? "" : addPlanningDays(end, 1), time_zone: timeZone };
  const occurrences = usePlanningQuery(runtime, `archive:occurrences:${JSON.stringify(range)}`, () => runtime.recurrenceList({ range, limit: 1000, item_id: null, archive: "archived" }), tab === "event" && start !== "" && end !== "" && start <= end);
  return <section className="planning-archive-panel" aria-label="归档">
    <header className="planning-section-header"><fieldset className="planning-view-segment" aria-label="归档类型">{([ ["event", "日程"], ["task", "任务"] ] as const).map(([value, label]) => <button key={value} type="button" aria-pressed={tab === value} onClick={() => setTab(value)}>{label}</button>)}</fieldset>
      <button type="button" className="planning-icon-button" title="刷新归档" aria-label="刷新归档" disabled={items.pending || occurrences.pending} onClick={() => { items.refresh(); occurrences.refresh(); }}><RefreshCw size={16} /></button>
    </header>
    <ul className="planning-record-list">{items.data?.items.map((item) => <PlanningArchivedItem key={item.item_id} runtime={runtime} item={item} onSelect={onSelect} />)}</ul>
    {items.pending ? <p className="planning-loading">正在读取归档…</p> : items.data?.items.length === 0 ? <p className="planning-muted">暂无已归档{tab === "task" ? "任务" : "单次日程"}</p> : null}
    {items.error !== null ? <p className="planning-error" role="alert">{planningErrorMessage(items.error)}</p> : null}
    {items.data?.next_cursor != null ? <button type="button" className="planning-button" disabled={items.pending} onClick={items.loadMore}>显示更多</button> : null}
    {tab === "event" ? <section className="planning-occurrence-history" aria-label="重复日程历史">
      <h3>重复日程历史</h3><div className="planning-filter-bar"><label>开始日期<input aria-label="历史开始日期" type="date" value={start} onChange={(event) => setStart(event.currentTarget.value)} /></label><label>结束日期<input aria-label="历史结束日期" type="date" min={start} value={end} onChange={(event) => setEnd(event.currentTarget.value)} /></label></div>
      {start === "" || end === "" || start > end ? <p className="planning-error" role="alert">请填写有效历史日期范围</p> : null}
      <ul className="planning-record-list">{occurrences.data?.occurrences.map((occurrence) => <PlanningArchivedOccurrence key={occurrence.occurrence_id} runtime={runtime} occurrence={occurrence} />)}</ul>
      {occurrences.pending ? <p className="planning-loading">正在读取历史…</p> : occurrences.data?.occurrences.length === 0 ? <p className="planning-muted">这段日期暂无重复日程历史</p> : null}
      {occurrences.data?.has_more ? <p className="planning-muted">历史结果超过 1000 项，请缩小日期范围继续查看。</p> : null}
      {occurrences.error !== null ? <p className="planning-error" role="alert">{planningErrorMessage(occurrences.error)}</p> : null}
    </section> : null}
  </section>;
}
function PlanningArchivedItem({ runtime, item, onSelect }: Readonly<{ runtime: PlanningRuntimePort; item: PlanningReadonly<PlanningItemSummary>; onSelect: (id: string) => void }>) {
  const [confirm, setConfirm] = useState(false);
  const mutation = usePlanningResourceMutation(runtime);
  const remove = async () => {
    const mutationId = createPlanningMutationId();
    await mutation.execute({ mutationId, operation: "item_delete", label: "删除归档",
      send: () => runtime.itemDelete({ mutation_id: mutationId, precondition: planningPrecondition(item) }),
      lookup: () => runtime.operationGet({ mutation_id: mutationId }) });
  };
  return <li className="planning-archive-row"><div className="planning-archive-row-main"><button type="button" className="planning-record" onClick={() => onSelect(item.item_id)}><span className="planning-record-main"><strong>{item.title}</strong><span>{item.kind === "task" ? item.task_date ?? "无截止日期" : historyScheduleLabel(item.schedule)}</span></span></button><button type="button" className="planning-icon-button" title="删除归档" aria-label={`删除归档 ${item.title}`} disabled={mutation.frozen} onClick={() => setConfirm(true)}><Trash2 size={16} /></button></div>
    {confirm ? <div className="planning-confirm"><p>{item.kind === "task" && item.task_has_children ? "删除这个任务及其整支子任务？此操作不可撤销。" : "删除这项归档？此操作不可撤销。"}</p><div className="planning-actions"><button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => { setConfirm(false); void remove(); }}>删除</button><button type="button" className="planning-button" disabled={mutation.busy} onClick={() => setConfirm(false)}>取消</button></div></div> : null}<PlanningResourceMutationFeedback state={mutation} />
  </li>;
}
function PlanningArchivedOccurrence({ runtime, occurrence }: Readonly<{ runtime: PlanningRuntimePort; occurrence: PlanningReadonly<PlanningOccurrence> }>) {
  const [confirm, setConfirm] = useState(false);
  const mutation = usePlanningResourceMutation(runtime);
  const remove = async () => {
    const mutationId = createPlanningMutationId();
    await mutation.execute({ mutationId, operation: "planning.occurrence.change", label: "删除这次日程历史",
      send: () => runtime.occurrenceChange({ mutation_id: mutationId, series_id: occurrence.series_id, occurrence_id: occurrence.occurrence_id,
        expected_revision: occurrence.revision, action: "delete", original_schedule: occurrence.original_schedule as PlanningOccurrence["original_schedule"], schedule: null }),
      lookup: () => runtime.scheduleOperationGet({ mutation_id: mutationId }) });
  };
  return <li className="planning-archive-row"><div className="planning-archive-row-main"><span className="planning-record-main"><strong>{occurrence.title}</strong><span>{historyScheduleLabel(occurrence.schedule)}</span></span><button type="button" className="planning-icon-button" title="删除这次历史" aria-label={`删除这次历史 ${occurrence.title}`} disabled={mutation.frozen} onClick={() => setConfirm(true)}><Trash2 size={16} /></button></div>
    {confirm ? <div className="planning-confirm"><p>只删除这次发生的历史，不影响未来重复日程。此操作不可撤销。</p><div className="planning-actions"><button type="button" className="planning-button" disabled={mutation.frozen} onClick={() => { setConfirm(false); void remove(); }}>删除</button><button type="button" className="planning-button" disabled={mutation.busy} onClick={() => setConfirm(false)}>取消</button></div></div> : null}<PlanningResourceMutationFeedback state={mutation} />
  </li>;
}
