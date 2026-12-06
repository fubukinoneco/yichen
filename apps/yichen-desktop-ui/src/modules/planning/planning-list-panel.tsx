import {
  Archive,
  CalendarDays,
  ChevronDown,
  ChevronRight,
  ListTodo,
  Plus,
  RefreshCw,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type {
  PlanningItemSummary,
  PlanningListFilters,
  PlanningTaskProgress,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  createPlanningMutationId,
  type PlanningReadonly,
  type PlanningRuntimePort,
  planningPrecondition,
} from "./api.js";
import {
  PLANNING_STATUS_LABELS,
  planningScheduleLabel,
} from "./calendar/items.js";
import {
  executePlanningMutation,
  PlanningMutationUncertainError,
  planningErrorMessage,
} from "./errors.js";
import { subscribePlanningOperationResults } from "./pending-operations.js";
import { usePlanningList } from "./use-planning-list.js";

function PlanningTaskRow({
  runtime,
  item,
  progress,
  filters,
  selectedId,
  onSelect,
  onCreateChild,
  compact,
}: Readonly<{
  runtime: PlanningRuntimePort;
  item: PlanningReadonly<PlanningItemSummary>;
  progress?: PlanningReadonly<PlanningTaskProgress> | undefined;
  filters: PlanningListFilters;
  selectedId?: string;
  onSelect: (itemId: string) => void;
  onCreateChild?: (itemId: string) => void;
  compact: boolean;
}>) {
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const live = useRef(true);
  const running = useRef(false);
  const mutationId = useRef<string | null>(null);
  const childrenFilter = {
    ...filters,
    task_statuses: [],
    roots_only: false,
    parent_task_id: item.item_id,
    undated_only: false,
  };
  const children = usePlanningList(
    runtime,
    `tasks:children:${JSON.stringify(childrenFilter)}`,
    (cursor) =>
      runtime.itemsList({
        page: { cursor, limit: 50 },
        filters: childrenFilter,
      }),
    expanded && item.task_has_children,
  );
  const childProgress = new Map(
    children.data?.task_progress.map((value) => [value.task_id, value]) ?? [],
  );
  const percent =
    progress === undefined || progress.total_leaf_tasks === 0
      ? 0
      : Math.round(
          (100 * progress.completed_leaf_tasks) / progress.total_leaf_tasks,
        );
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  useEffect(
    () =>
      subscribePlanningOperationResults(runtime, (result) => {
        if (!live.current || mutationId.current !== result.mutationId) return;
        mutationId.current = null;
        if (result.status === "committed") setError(null);
        else setError(result.error);
      }),
    [runtime],
  );
  const complete = async (completed: boolean) => {
    if (
      running.current ||
      item.task_has_children ||
      item.effectively_archived ||
      error instanceof PlanningMutationUncertainError
    )
      return;
    running.current = true;
    setBusy(true);
    setError(null);
    const id = createPlanningMutationId();
    mutationId.current = id;
    try {
      await executePlanningMutation(runtime, id, "task_complete", () =>
        runtime.taskComplete({
          mutation_id: id,
          precondition: planningPrecondition(item),
          completed,
        }),
      );
    } catch (failure) {
      if (live.current) setError(failure);
    } finally {
      running.current = false;
      if (live.current) setBusy(false);
    }
  };
  return (
    <li className="planning-task-node">
      <div
        className={`planning-task-row${item.task_status === "completed" ? " is-complete" : ""}${selectedId === item.item_id ? " is-selected" : ""}`}
      >
        {item.task_has_children ? (
          <button
            type="button"
            className="planning-icon-button planning-task-expand"
            title={expanded ? "收起" : "展开"}
            aria-label={`${item.title} ${expanded ? "收起" : "展开"}子任务`}
            aria-expanded={expanded}
            onClick={() => setExpanded((value) => !value)}
          >
            {expanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
          </button>
        ) : (
          <span className="planning-task-expand-space" />
        )}
        {item.task_has_children ? (
          <ListTodo
            className="planning-task-parent-icon"
            size={16}
            aria-label="父任务"
          />
        ) : (
          <input
            type="checkbox"
            className="planning-task-checkbox"
            aria-label={`${item.title} 完成`}
            checked={item.task_status === "completed"}
            disabled={
              busy ||
              item.effectively_archived ||
              error instanceof PlanningMutationUncertainError
            }
            onChange={(event) => void complete(event.currentTarget.checked)}
          />
        )}
        <button
          type="button"
          className="planning-task-content"
          aria-current={selectedId === item.item_id ? "true" : undefined}
          onClick={() => onSelect(item.item_id)}
        >
          <strong>{item.title}</strong>
          <span>
            {item.task_date ?? "无日期"}
            {item.task_has_children
              ? ` · ${PLANNING_STATUS_LABELS[item.task_status ?? "todo"]}`
              : ""}
          </span>
        </button>
        {item.task_has_children && progress !== undefined ? (
          <span className="planning-task-progress">
            <b>{percent}%</b>
            <span
              role="progressbar"
              aria-label={`${item.title} 进度`}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={percent}
            >
              <i style={{ width: `${percent}%` }} />
            </span>
          </span>
        ) : null}
        {!compact &&
        !item.effectively_archived &&
        onCreateChild !== undefined ? (
          <button
            type="button"
            className="planning-icon-button planning-task-add"
            title="新建子任务"
            aria-label={`${item.title} 新建子任务`}
            onClick={() => onCreateChild(item.item_id)}
          >
            <Plus size={15} />
          </button>
        ) : null}
      </div>
      {error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(error)}
        </p>
      ) : null}
      {expanded && item.task_has_children ? (
        <div className="planning-task-children">
          {children.error !== null ? (
            <p className="planning-error" role="alert">
              {planningErrorMessage(children.error)}{" "}
              <button
                type="button"
                className="planning-text-button"
                onClick={children.refresh}
              >
                重试
              </button>
            </p>
          ) : null}
          {children.data === null && children.pending ? (
            <p className="planning-muted">正在读取</p>
          ) : null}
          <ul
            className="planning-task-tree"
            aria-label={`${item.title} 子任务`}
          >
            {children.data?.items.map((child) => (
              <PlanningTaskRow
                key={child.item_id}
                runtime={runtime}
                item={child}
                progress={childProgress.get(child.item_id)}
                filters={filters}
                {...(selectedId === undefined ? {} : { selectedId })}
                onSelect={onSelect}
                {...(onCreateChild === undefined ? {} : { onCreateChild })}
                compact={compact}
              />
            ))}
          </ul>
          {children.data?.next_cursor != null ? (
            <button
              type="button"
              className="planning-text-button"
              disabled={children.pending}
              onClick={children.loadMore}
            >
              更多子任务
            </button>
          ) : null}
        </div>
      ) : null}
    </li>
  );
}

export function PlanningListPanel({
  runtime,
  title,
  filters,
  onSelect,
  onCreate,
  onCreateChild,
  selectedId,
  compact = false,
}: Readonly<{
  runtime: PlanningRuntimePort;
  title: string;
  filters: PlanningListFilters;
  onSelect: (itemId: string) => void;
  onCreate?: () => void;
  onCreateChild?: (itemId: string) => void;
  selectedId?: string;
  compact?: boolean;
}>) {
  const query = usePlanningList(runtime, JSON.stringify(filters), (cursor) =>
    runtime.itemsList({ page: { cursor, limit: compact ? 20 : 50 }, filters }),
  );
  const progress = new Map(
    query.data?.task_progress.map((value) => [value.task_id, value]) ?? [],
  );
  return (
    <section
      className={`planning-list-panel${compact ? " planning-list-panel--compact" : ""}`}
      aria-label={title}
    >
      <header className="planning-section-header">
        <h2>{title}</h2>
        <div className="planning-actions">
          <button
            type="button"
            className="planning-icon-button"
            title="刷新"
            aria-label={`刷新${title}`}
            disabled={query.pending}
            onClick={query.refresh}
          >
            <RefreshCw size={16} />
          </button>
          {onCreate !== undefined ? (
            <button
              type="button"
              className="planning-icon-button"
              title="新建"
              aria-label={`新建${title}`}
              onClick={onCreate}
            >
              <Plus size={16} />
            </button>
          ) : null}
        </div>
      </header>
      {query.error !== null ? (
        <p className="planning-error" role="alert">
          {planningErrorMessage(query.error)}
        </p>
      ) : null}
      <ul
        className="planning-task-tree planning-record-list"
        aria-busy={query.pending}
      >
        {query.data?.items.map((item) =>
          item.kind === "task" ? (
            <PlanningTaskRow
              key={item.item_id}
              runtime={runtime}
              item={item}
              progress={progress.get(item.item_id)}
              filters={filters}
              {...(selectedId === undefined ? {} : { selectedId })}
              onSelect={onSelect}
              {...(onCreateChild === undefined ? {} : { onCreateChild })}
              compact={compact}
            />
          ) : (
            <li key={item.item_id}>
              <button
                type="button"
                className="planning-record planning-record--event"
                onClick={() => onSelect(item.item_id)}
              >
                <span className="planning-record-icon">
                  {item.effectively_archived ? (
                    <Archive size={16} />
                  ) : (
                    <CalendarDays size={16} />
                  )}
                </span>
                <span className="planning-record-main">
                  <strong>{item.title}</strong>
                  <span>{planningScheduleLabel(item.schedule)}</span>
                </span>
              </button>
            </li>
          ),
        )}
      </ul>
      {query.data !== null && query.data.items.length === 0 ? (
        <p className="planning-empty">暂无记录</p>
      ) : null}
      {query.data === null && query.pending ? (
        <p className="planning-muted">正在读取</p>
      ) : null}
      {query.data?.next_cursor != null ? (
        <button
          type="button"
          className="planning-button planning-load-more"
          disabled={query.pending}
          onClick={query.loadMore}
        >
          {query.pending ? "正在读取" : "显示更多"}
        </button>
      ) : null}
    </section>
  );
}
