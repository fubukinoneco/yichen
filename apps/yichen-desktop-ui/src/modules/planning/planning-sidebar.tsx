import { Archive, CalendarDays, ChartNoAxesCombined, ListTodo, Plus } from "lucide-react";
import type { PlanningRuntimePort } from "./api.js";
import { createPlanningDateFormatter, planningSystemTimeZone } from "./calendar/dates.js";
import { PlanningPendingOperationView } from "./pending-operation-view.js";
import type { PlanningOpenTarget } from "./planning-page.js";
import { PlanningSidebarOverview } from "./planning-sidebar-overview.js";
import { usePlanningStyleSheet } from "./planning-style.js";
import { PlanningResourcePendingView } from "./use-resource-mutation.js";
import { planningRuntimeViewKey } from "./view-scope.js";

export type PlanningSidebarProps = Readonly<{ runtime: PlanningRuntimePort; timeZone?: string; onOpen: (target?: PlanningOpenTarget) => void }>;
export function PlanningSidebar(props: PlanningSidebarProps) {
  usePlanningStyleSheet();
  return <PlanningSidebarContent key={planningRuntimeViewKey(props.runtime)} {...props} />;
}
function PlanningSidebarContent({ runtime, timeZone = planningSystemTimeZone(), onOpen }: PlanningSidebarProps) {
  const today = createPlanningDateFormatter(timeZone)(Date.now()).date;
  return <PlanningSidebarOverview runtime={runtime} timeZone={timeZone} onOpen={onOpen} pendingOperations={<PlanningResourcePendingView runtime={runtime} />}>
    <div className="planning-sidebar-create-actions">
      <button type="button" className="planning-button" onClick={() => onOpen({ kind: "task", date: today })}><Plus size={15} /><ListTodo size={15} />新任务</button>
      <button type="button" className="planning-button" onClick={() => onOpen({ kind: "event", date: today })}><Plus size={15} /><CalendarDays size={15} />新日程</button>
      <button type="button" className="planning-icon-button" title="总览分析" aria-label="总览分析" onClick={() => onOpen({ view: "finance", financeSection: "overview" })}><ChartNoAxesCombined size={16} /></button>
      <button type="button" className="planning-icon-button" title="归档" aria-label="归档" onClick={() => onOpen({ view: "archive" })}><Archive size={16} /></button>
    </div>
    <PlanningPendingOperationView runtime={runtime} />
  </PlanningSidebarOverview>;
}
