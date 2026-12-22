import {
  AlertTriangle,
  CheckCircle2,
  ChevronRight,
  ClipboardCheck,
  Database,
  FileClock,
  Info,
  LoaderCircle,
  Pause,
  Play,
  RefreshCw,
  RotateCcw,
  Square,
} from "lucide-react";

import type {
  ResourceControlPlaneDetail,
  ResourceReviewSlotKind,
  ResourceReviewSlotState,
  ResourceTaskProjection,
  ResourceTaskState,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import {
  RESOURCE_STAGE2_CANCEL_CONFIRMATION,
  type ResourceControlPlaneController,
  type ResourceControlPlaneStage2Action,
  resourceStage2TaskActions,
} from "./resource-control-plane-controller.js";
import "./resource-control-plane-view.css";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";

const SLOT_LABELS: Readonly<Record<ResourceReviewSlotKind, string>> = {
  facts: "事实",
  information: "信息",
  knowledge: "知识",
};

const SLOT_STATE_LABELS: Readonly<Record<ResourceReviewSlotState, string>> = {
  missing: "缺失",
  queued: "排队",
  running: "执行中",
  waiting: "等待",
  review: "待审核",
  publishing: "发布中",
  published: "已发布",
  returned: "已退回",
  rejected: "已驳回",
  stale: "已过期",
  integrity_blocked: "完整性阻断",
  failed: "失败",
  cancelled: "已取消",
  not_applicable: "不适用",
};

const TASK_STATE_LABELS: Readonly<Record<ResourceTaskState, string>> = {
  queued: "排队",
  running: "执行中",
  cancelling: "正在取消",
  waiting: "等待",
  review: "待审核",
  publishing: "发布中",
  published: "已发布",
  failed: "失败",
  cancelled: "已取消",
  stale: "已过期",
};

const SLOT_STATES = Object.keys(SLOT_STATE_LABELS) as ResourceReviewSlotState[];

function formatTime(unixMs: number): string {
  return new Intl.DateTimeFormat("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  }).format(new Date(unixMs));
}

function taskSubjectLabel(task: ResourceTaskProjection): string {
  switch (task.subject.kind) {
    case "item":
      return `资源项 ${task.subject.item_id}`;
    case "file":
      return `文件 ${task.subject.entry_id}`;
    case "resource":
      return "资源包";
  }
  return "资源目标";
}

function stage2TaskControlState(
  controller: ResourceControlPlaneController,
  task: ResourceTaskProjection,
) {
  const snapshot = controller.stage2SessionsByTaskId.get(task.task_id);
  const matchingSnapshot =
    snapshot?.sourceId === task.source_id &&
    snapshot.sourceRevision === task.source_revision
      ? snapshot
      : undefined;
  return {
    snapshot: matchingSnapshot,
    actions: resourceStage2TaskActions(task, matchingSnapshot?.session),
    actionState: controller.stage2ActionsByTaskId.get(task.task_id),
  };
}

function stage2TaskHasControlSurface(
  controller: ResourceControlPlaneController,
  task: ResourceTaskProjection,
): boolean {
  if (task.stage !== "stage2") return false;
  const { snapshot, actions, actionState } = stage2TaskControlState(
    controller,
    task,
  );
  return (
    actions.length > 0 ||
    snapshot?.state === "loading" ||
    snapshot?.state === "error" ||
    actionState?.busy === true ||
    typeof actionState?.error === "string"
  );
}

function Stage2TaskControl({
  controller,
  task,
}: Readonly<{
  controller: ResourceControlPlaneController;
  task: ResourceTaskProjection;
}>) {
  if (task.stage !== "stage2") return null;
  const { snapshot, actions, actionState } = stage2TaskControlState(
    controller,
    task,
  );
  const loading = snapshot?.state === "loading" || actionState?.busy === true;
  if (actions.length === 0) {
    if (snapshot?.state === "loading") {
      return (
        <span
          className="resource-control-plane__task-action-status"
          title="正在确认第二阶段会话状态"
        >
          <LoaderCircle className="resource-control-plane__spin" size={15} />
        </span>
      );
    }
    if (snapshot?.state === "error") {
      return (
        <button
          className="resource-control-plane__task-action"
          type="button"
          title={snapshot.error ?? "重新读取第二阶段会话状态"}
          aria-label="重新读取第二阶段会话状态"
          onClick={(event) => {
            event.stopPropagation();
            void controller.loadStage2TaskSession(task, true);
          }}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} aria-hidden="true" />
        </button>
      );
    }
    return null;
  }
  return (
    <span className="resource-control-plane__task-action-wrap">
      {actions.map((action, index) => {
        const presentation: Readonly<
          Record<
            ResourceControlPlaneStage2Action["kind"],
            Readonly<{ label: string; icon: typeof Pause }>
          >
        > = {
          pause: { label: "暂停第二阶段任务", icon: Pause },
          resume: { label: "继续第二阶段任务", icon: Play },
          retry: {
            label: `重试失败节点 ${action.nodeId ?? ""}`.trim(),
            icon: RotateCcw,
          },
          cancel: { label: "取消第二阶段任务", icon: Square },
        };
        const { label, icon: ActionIcon } = presentation[action.kind];
        return (
          <button
            key={action.kind}
            className="resource-control-plane__task-action"
            type="button"
            title={label}
            aria-label={label}
            disabled={loading}
            onClick={(event) => {
              event.stopPropagation();
              if (
                action.kind === "cancel" &&
                !window.confirm(RESOURCE_STAGE2_CANCEL_CONFIRMATION)
              ) {
                return;
              }
              void controller.runStage2TaskAction(task, action.kind);
            }}
            {...effectAttributes("press_feedback")}
          >
            {loading && index === 0 ? (
              <LoaderCircle
                className="resource-control-plane__spin"
                size={15}
              />
            ) : (
              <ActionIcon size={15} aria-hidden="true" />
            )}
          </button>
        );
      })}
      {actionState?.error === null ||
      actionState?.error === undefined ? null : (
        <small
          className="resource-control-plane__task-action-error"
          title={actionState.error}
          role="alert"
        >
          操作失败
        </small>
      )}
    </span>
  );
}

function ResourceSlotState({
  slot,
  state,
  onOpenReview,
}: Readonly<{
  slot: ResourceReviewSlotKind;
  state: ResourceReviewSlotState;
  onOpenReview?: (slot: ResourceReviewSlotKind) => void;
}>) {
  const needsReview = state === "review" || state === "returned";
  return (
    <span className="resource-control-plane__slot">
      <span>{SLOT_LABELS[slot]}</span>
      <strong data-state={state}>{SLOT_STATE_LABELS[state]}</strong>
      {!needsReview || onOpenReview === undefined ? null : (
        <button
          type="button"
          title={`打开${SLOT_LABELS[slot]}审核`}
          aria-label={`打开${SLOT_LABELS[slot]}审核`}
          onClick={(event) => {
            event.stopPropagation();
            onOpenReview(slot);
          }}
          {...effectAttributes("press_feedback")}
        >
          <ClipboardCheck size={14} aria-hidden="true" />
        </button>
      )}
    </span>
  );
}

function ResourceControlPlaneDetailView({
  controller,
  detail,
  loading,
  error,
  onRetry,
}: Readonly<{
  controller: ResourceControlPlaneController;
  detail: ResourceControlPlaneDetail | null;
  loading: boolean;
  error: string | null;
  onRetry: () => void;
}>) {
  if (loading && detail === null) {
    return (
      <div className="resource-control-plane__state" role="status">
        <LoaderCircle className="resource-control-plane__spin" size={17} />
        正在读取资源详情
      </div>
    );
  }
  if (error !== null) {
    return (
      <div className="resource-control-plane__state is-error" role="alert">
        <AlertTriangle size={17} />
        <span>{error}</span>
        <button
          type="button"
          onClick={onRetry}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} />
          重试
        </button>
      </div>
    );
  }
  if (detail === null) return null;
  const stage2ControlTasks = detail.tasks.filter((task) =>
    stage2TaskHasControlSurface(controller, task),
  );
  return (
    <section
      className="resource-control-plane__detail"
      aria-label="资源控制详情"
    >
      <div className="resource-control-plane__detail-heading">
        <strong>资源 #{detail.summary.resource_id}</strong>
        <span>投影 r{detail.summary.projection_revision}</span>
        <span>{detail.tasks.length} 个关联任务</span>
      </div>
      <div className="resource-control-plane__detail-grid">
        <div>
          <span>事实覆盖</span>
          <strong>
            {detail.rollup.facts.verified_receipt_count} /{" "}
            {detail.rollup.facts.required_unit_count}
          </strong>
        </div>
        <div>
          <span>信息覆盖</span>
          <strong>
            {detail.rollup.information.published_item_count} /{" "}
            {detail.rollup.information.roster_item_count}
          </strong>
        </div>
      </div>
      {stage2ControlTasks.length === 0 ? null : (
        <fieldset className="resource-control-plane__detail-actions">
          <legend>第二阶段控制</legend>
          {stage2ControlTasks.map((task) => (
            <span
              className="resource-control-plane__detail-action-row"
              key={task.task_id}
            >
              <span className="resource-control-plane__detail-action-subject">
                {taskSubjectLabel(task)}
              </span>
              <small>{TASK_STATE_LABELS[task.state]}</small>
              <Stage2TaskControl controller={controller} task={task} />
            </span>
          ))}
        </fieldset>
      )}
    </section>
  );
}

export function ResourceControlPlaneView({
  controller,
  resourceNames = new Map(),
  onOpenReview,
}: Readonly<{
  controller: ResourceControlPlaneController;
  resourceNames?: ReadonlyMap<number, string>;
  onOpenReview?: (slot: ResourceReviewSlotKind, resourceId: number) => void;
}>) {
  const completeCount = controller.resources.filter(
    (entry) => entry.complete,
  ).length;
  const actionCount = controller.resources.filter(
    (entry) => entry.action_required,
  ).length;
  const resourcesLoading = controller.resourceState === "loading";
  const tableVisible = controller.ownerId !== null && controller.resourceError === null && controller.resources.length > 0;
  const resourcePager = controller.resourceNextCursor === null ? null : (
    <button
      className="resource-control-plane__more"
      type="button"
      disabled={resourcesLoading}
      onClick={() => void controller.loadMoreResources()}
      {...effectAttributes("press_feedback")}
    >
      加载更多资源
    </button>
  );
  return (
    <section className="resource-control-plane" aria-label="资源控制面">
      <header className="resource-control-plane__header">
        <div>
          <h2>
            <Database size={19} aria-hidden="true" />
            资源控制面
          </h2>
          <p>
            <span>{controller.resources.length} 个资源</span>
            <span>{completeCount} 个完整完成</span>
            <span>{actionCount} 个需要处理</span>
          </p>
        </div>
        <button
          type="button"
          title="刷新资源状态"
          aria-label="刷新资源状态"
          disabled={resourcesLoading}
          onClick={() => void controller.refreshAll()}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            className={
              resourcesLoading ? "resource-control-plane__spin" : undefined
            }
            size={16}
          />
        </button>
      </header>

      <div className="resource-control-plane__resource-filters">
        <label>
          <span>完成状态</span>
          <select
            value={controller.resourceFilter.completion}
            onChange={(event) =>
              controller.setResourceFilter({
                ...controller.resourceFilter,
                completion: event.target
                  .value as ResourceControlPlaneController["resourceFilter"]["completion"],
              })
            }
          >
            <option value="all">全部</option>
            <option value="incomplete">未完整完成</option>
            <option value="complete">完整完成</option>
          </select>
        </label>
        <label>
          <span>审核槽</span>
          <select
            value={controller.resourceFilter.slot}
            onChange={(event) =>
              controller.setResourceFilter({
                ...controller.resourceFilter,
                slot: event.target
                  .value as ResourceControlPlaneController["resourceFilter"]["slot"],
              })
            }
          >
            <option value="all">全部</option>
            <option value="facts">事实</option>
            <option value="information">信息</option>
          </select>
        </label>
        <label>
          <span>槽状态</span>
          <select
            value={controller.resourceFilter.slotState}
            disabled={controller.resourceFilter.slot === "all"}
            onChange={(event) =>
              controller.setResourceFilter({
                ...controller.resourceFilter,
                slotState: event.target
                  .value as ResourceControlPlaneController["resourceFilter"]["slotState"],
              })
            }
          >
            <option value="all">全部</option>
            {SLOT_STATES.map((state) => (
              <option key={state} value={state}>
                {SLOT_STATE_LABELS[state]}
              </option>
            ))}
          </select>
        </label>
        <label className="resource-control-plane__check-filter">
          <input
            type="checkbox"
            checked={controller.resourceFilter.actionRequired}
            onChange={(event) =>
              controller.setResourceFilter({
                ...controller.resourceFilter,
                actionRequired: event.target.checked,
              })
            }
          />
          <span>只看需要处理</span>
        </label>
      </div>

      {controller.ownerId === null ? (
        <div className="resource-control-plane__state" role="status">
          <Info size={17} />
          当前无法确认登录身份
        </div>
      ) : controller.resourceError !== null ? (
        <div className="resource-control-plane__state is-error" role="alert">
          <AlertTriangle size={17} />
          <span>{controller.resourceError}</span>
          <button
            type="button"
            onClick={() => void controller.refreshResources()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw size={15} />
            重试
          </button>
        </div>
      ) : resourcesLoading && controller.resources.length === 0 ? (
        <div className="resource-control-plane__state" role="status">
          <LoaderCircle className="resource-control-plane__spin" size={17} />
          正在读取资源状态
        </div>
      ) : controller.resources.length === 0 ? (
        <div className="resource-control-plane__state" role="status">
          <Database size={17} />
          当前筛选下没有资源
        </div>
      ) : (
        <ResourceTable
          label="资源控制面状态表"
          viewportClassName="resource-control-plane__resource-table-wrap"
          className="resource-control-plane__resource-table"
          loading={resourcesLoading}
          scrollKey={JSON.stringify(controller.resourceFilter)}
          pager={resourcePager}
          columns={resourceTableColumns([
            ["资源", 188, 110], ["事实", 114, 72], ["信息", 114, 72],
            ["总状态", 105, 72], ["任务", 65, 52], ["更新时间", 116, 76],
          ])}
        >
            <tbody>
              {controller.resources.map((entry) => (
                <tr
                  key={entry.resource_id}
                  className={
                    controller.selectedResourceId === entry.resource_id
                      ? "is-selected"
                      : undefined
                  }
                  onClick={() => controller.selectResource(entry.resource_id)}
                >
                  <th scope="row">
                    <strong className="resource-control-plane__resource-name">
                      {resourceNames.get(entry.resource_id) ??
                        `资源 #${entry.resource_id}`}
                    </strong>
                    <small className="resource-control-plane__resource-id">
                      #{entry.resource_id}
                    </small>
                    <button
                      type="button"
                      title={`查看资源 #${entry.resource_id} 控制面详情`}
                      aria-label={`查看资源 #${entry.resource_id} 控制面详情`}
                      onClick={(event) => {
                        event.stopPropagation();
                        controller.selectResource(entry.resource_id);
                      }}
                      {...effectAttributes("press_feedback")}
                    >
                      <ChevronRight size={14} aria-hidden="true" />
                    </button>
                  </th>
                  <td>
                    <ResourceSlotState
                      slot="facts"
                      state={entry.facts_state}
                      {...(onOpenReview === undefined
                        ? {}
                        : {
                            onOpenReview: (slot) =>
                              onOpenReview(slot, entry.resource_id),
                          })}
                    />
                  </td>
                  <td>
                    <ResourceSlotState
                      slot="information"
                      state={entry.information_state}
                      {...(onOpenReview === undefined
                        ? {}
                        : {
                            onOpenReview: (slot) =>
                              onOpenReview(slot, entry.resource_id),
                          })}
                    />
                  </td>
                  <td>
                    <span
                      className="resource-control-plane__complete"
                      data-complete={entry.complete}
                      data-action-required={entry.action_required}
                    >
                      {entry.complete ? (
                        <CheckCircle2 size={15} />
                      ) : entry.action_required ? (
                        <AlertTriangle size={15} />
                      ) : (
                        <FileClock size={15} />
                      )}
                      {entry.complete
                        ? "完整完成"
                        : entry.action_required
                          ? "需要处理"
                          : "处理中"}
                    </span>
                  </td>
                  <td>{entry.task_count}</td>
                  <td>{formatTime(entry.updated_at_unix_ms)}</td>
                </tr>
              ))}
            </tbody>
        </ResourceTable>
      )}
      {tableVisible ? null : resourcePager}

      <ResourceControlPlaneDetailView
        controller={controller}
        detail={controller.selectedDetail}
        loading={controller.detailState === "loading"}
        error={controller.detailError}
        onRetry={() => {
          if (controller.selectedResourceId !== null) {
            void controller.loadDetail(controller.selectedResourceId, true);
          }
        }}
      />
    </section>
  );
}
