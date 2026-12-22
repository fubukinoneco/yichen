import {
  Activity,
  AlertTriangle,
  ChevronDown,
  ChevronUp,
  Clock3,
  LoaderCircle,
  Pause,
  Play,
  XCircle,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  type ResourceIndexActivityStoreSnapshot,
  resourceIndexActivityIsLive,
  resourceIndexActivityNotice,
  resourceIndexActivityTerminalStatus,
} from "../../platform/resource-index-activity-store.js";
import type {
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexClassificationConfirmationRequest,
  ResourceManagerIndexClassificationConfirmationResult,
  ResourceManagerIndexClassificationPipelineChoice,
  ResourceManagerIndexControlAction,
  ResourceManagerIndexControlDisposition,
  ResourceManagerIndexControlResult,
  ResourceManagerIndexFrozenRouteActivity,
  ResourceManagerIndexItemProgress,
  ResourceManagerIndexPendingClassificationConfirmation,
  ResourceManagerIndexRunCheckpointActivity,
  ResourceManagerIndexRunProgress,
} from "../../platform/resource-manager-runtime.js";

type ResourceIndexPackageItem = Readonly<{
  key: string;
  itemId: string;
  displayName: string;
  progress: ResourceManagerIndexItemProgress | null;
  confirmationItem:
    | ResourceManagerIndexPendingClassificationConfirmation["items"][number]
    | null;
}>;

type ResourceIndexPackageGroup = Readonly<{
  run: ResourceManagerIndexRunProgress;
  checkpoint: ResourceManagerIndexRunCheckpointActivity | undefined;
  confirmation: ResourceManagerIndexPendingClassificationConfirmation | null;
  items: readonly ResourceIndexPackageItem[];
}>;

export type ResourceIndexSnapshotAggregate = Readonly<{
  totalCount: number;
  completedCount: number;
  failedCount: number;
  cancelledCount: number;
  activeCount: number;
  waitingCount: number;
  progressBasisPoints: number;
}>;

export function resolveResourceIndexActivitySelection(
  activities: readonly ResourceManagerIndexBatchActivity[],
  selectedBatchId: string | null,
): ResourceManagerIndexBatchActivity | null {
  if (selectedBatchId !== null) {
    const selected = activities.find(
      (activity) => activity.batch.batch_id === selectedBatchId,
    );
    if (selected !== undefined) return selected;
  }
  return activities.find(resourceIndexActivityIsLive) ?? activities[0] ?? null;
}

export type ResourceIndexActivityControlAvailability = Readonly<{
  canPause: boolean;
  canResume: boolean;
  canCancel: boolean;
}>;

export function resourceIndexActivityControlAvailability(
  activity: ResourceManagerIndexBatchActivity,
): ResourceIndexActivityControlAvailability {
  if (resourceIndexActivityTerminalStatus(activity) !== null) {
    return { canPause: false, canResume: false, canCancel: false };
  }
  const control = activity.progress.control.state;
  const live = resourceIndexActivityIsLive(activity);
  return {
    canPause: control === "active" && live,
    canResume: control === "paused" || control === "pause_requested",
    canCancel:
      (live || control === "paused") &&
      (control === "active" ||
        control === "pause_requested" ||
        control === "paused" ||
        control === "cancel_requested"),
  };
}

const dateTimeFormatter = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

export function ResourceIndexActivityPanel({
  snapshot,
  entryNames,
  selectedBatchId: controlledSelectedBatchId,
  onSelectedBatchIdChange,
  onControl,
  onConfirmClassification,
}: Readonly<{
  snapshot: ResourceIndexActivityStoreSnapshot;
  entryNames?: ReadonlyMap<string, string>;
  selectedBatchId?: string | null;
  onSelectedBatchIdChange?: (batchId: string) => void;
  onControl: (
    activity: ResourceManagerIndexBatchActivity,
    action: ResourceManagerIndexControlAction,
  ) => Promise<ResourceManagerIndexControlResult>;
  onConfirmClassification: (
    request: ResourceManagerIndexClassificationConfirmationRequest,
  ) => Promise<ResourceManagerIndexClassificationConfirmationResult>;
}>) {
  const activities = snapshot.result?.activities ?? [];
  const [localSelectedBatchId, setLocalSelectedBatchId] = useState<
    string | null
  >(null);
  const selectedBatchId =
    controlledSelectedBatchId === undefined
      ? localSelectedBatchId
      : controlledSelectedBatchId;
  const activity = resolveResourceIndexActivitySelection(
    activities,
    selectedBatchId,
  );
  const [expanded, setExpanded] = useState(false);
  const [nowUnixMs, setNowUnixMs] = useState(() => Date.now());
  const [cancelBatchId, setCancelBatchId] = useState<string | null>(null);
  const [controlNotice, setControlNotice] = useState<string | null>(null);
  const [controlError, setControlError] = useState<string | null>(null);
  const [classificationSelections, setClassificationSelections] = useState<
    Readonly<Record<string, string>>
  >({});

  useEffect(() => {
    if (!activities.some(resourceIndexActivityIsLive)) return;
    setNowUnixMs(Date.now());
    const timerId = globalThis.setInterval(
      () => setNowUnixMs(Date.now()),
      1_000,
    );
    return () => globalThis.clearInterval(timerId);
  }, [activities]);

  const observedControlRevision =
    activity === null
      ? null
      : `${activity.batch.batch_id}:${activity.progress.control.revision}`;
  const observedControlRevisionRef = useRef(observedControlRevision);

  const runProgress = useMemo(
    () => (activity === null ? [] : sortedRunProgress(activity)),
    [activity],
  );
  const packageGroups = useMemo(
    () => (activity === null ? [] : resourceIndexPackageGroups(activity)),
    [activity],
  );
  const pendingConfirmations =
    activity?.pending_classification_confirmations ?? [];
  const pendingConfirmationTotal =
    activity?.pending_classification_confirmation_total_count ??
    pendingConfirmations.length;

  useEffect(() => {
    setClassificationSelections((current) => {
      const next: Record<string, string> = {};
      for (const confirmation of pendingConfirmations) {
        for (const item of confirmation.items) {
          const key = confirmationItemKey(confirmation.run_id, item.item_id);
          const currentChoice = current[key];
          const choice =
            confirmation.pipeline_options.find(
              (option) => pipelineChoiceKey(option) === currentChoice,
            ) ?? item.suggested_pipeline;
          if (choice != null) {
            next[key] = pipelineChoiceKey(choice);
          }
        }
      }
      const currentKeys = Object.keys(current);
      const nextKeys = Object.keys(next);
      if (
        currentKeys.length === nextKeys.length &&
        nextKeys.every((key) => current[key] === next[key])
      ) {
        return current;
      }
      return next;
    });
  }, [pendingConfirmations]);

  useEffect(() => {
    if (observedControlRevisionRef.current === observedControlRevision) return;
    observedControlRevisionRef.current = observedControlRevision;
    setCancelBatchId(null);
    setControlError(null);
    setControlNotice(null);
  }, [observedControlRevision]);

  function selectActivity(batchId: string): void {
    setLocalSelectedBatchId(batchId);
    onSelectedBatchIdChange?.(batchId);
    setCancelBatchId(null);
    setControlNotice(null);
    setControlError(null);
  }

  if (activity === null) {
    return (
      <section
        className="resource-index-activity"
        aria-label="索引任务"
        aria-busy={snapshot.loading}
      >
        <div className="resource-index-activity__empty">
          {snapshot.loading ? (
            <>
              <LoaderCircle
                className="resource-manager__spinner"
                size={15}
                aria-hidden="true"
              />
              <span>正在读取索引任务</span>
            </>
          ) : snapshot.error !== null ? (
            <>
              <AlertTriangle size={15} aria-hidden="true" />
              <span role="alert">{snapshot.error}</span>
            </>
          ) : (
            <>
              <Activity size={15} aria-hidden="true" />
              <span>暂无索引任务</span>
            </>
          )}
        </div>
      </section>
    );
  }

  const controlledActivity = activity;
  const { progress } = activity;
  const control = progress.control;
  const busy =
    snapshot.controllingBatchId !== null || snapshot.confirmingRunId !== null;
  const state = resourceIndexActivityStateLabel(activity);
  const stage1DirectRun = activity.batch.engine_selector === "stage1_direct_v1";
  const aggregate = aggregateResourceIndexSnapshot(activity);
  const progressValue = aggregate.progressBasisPoints;
  const itemProgressWindow = activity.item_progress ?? [];
  const itemProgressTotalCount = Math.max(
    itemProgressWindow.length,
    activity.item_progress_total_count ?? itemProgressWindow.length,
  );
  const currentRun =
    activity.run_progress.find(
      (run) => run.run_id === progress.current_run_id,
    ) ?? runProgress[0];
  const runCheckpoints = new Map(
    activity.run_checkpoints.map((checkpoint) => [
      checkpoint.run_id,
      checkpoint,
    ]),
  );
  const currentCheckpoint =
    currentRun === undefined
      ? (activity.run_checkpoints[0] ?? null)
      : (runCheckpoints.get(currentRun.run_id) ?? null);
  const currentRunIsTerminal =
    currentRun !== undefined && isTerminalRunStatus(currentRun.status);
  const currentSearchFailureLabel =
    currentCheckpoint === null
      ? null
      : webSearchFailureLabel(currentCheckpoint);
  const activityNotice = resourceIndexActivityNotice(activity);
  const feedbackCode = activityNotice?.feedbackCode ?? null;
  const waitingReason = resourceIndexFeedbackLabel(feedbackCode);
  const waitingIsPassive = activityNotice?.kind === "normal_wait";
  const exactErrorPath =
    progress.exact_error_path ??
    activity.run_progress.find((run) => run.exact_error_path !== null)
      ?.exact_error_path;
  const exhaustedModelCallLimit =
    runProgress.find(
      (run) =>
        run.status === "failed" &&
        modelCallNumber(runCheckpoints.get(run.run_id)) === run.max_attempts,
    )?.max_attempts ?? null;
  const stageModelCallsExhausted = exhaustedModelCallLimit !== null;
  const { canPause, canResume, canCancel } =
    resourceIndexActivityControlAvailability(activity);

  async function controlActivity(action: ResourceManagerIndexControlAction) {
    setControlError(null);
    setControlNotice(null);
    try {
      const result = await onControl(controlledActivity, action);
      setControlNotice(resourceIndexControlResultLabel(result));
      setCancelBatchId(null);
    } catch (error) {
      setControlError(resourceIndexControlErrorLabel(error));
    }
  }

  async function confirmClassification(
    confirmation: ResourceManagerIndexPendingClassificationConfirmation,
  ) {
    setControlError(null);
    setControlNotice(null);
    const selections = confirmation.items.map((item) => {
      const selected =
        classificationSelections[
          confirmationItemKey(confirmation.run_id, item.item_id)
        ];
      const pipeline = confirmation.pipeline_options.find(
        (option) => pipelineChoiceKey(option) === selected,
      );
      return pipeline === undefined
        ? null
        : { item_id: item.item_id, pipeline };
    });
    if (selections.some((selection) => selection === null)) {
      setControlError("请为每个待确认资源项选择分类处理流程。");
      return;
    }
    try {
      const result = await onConfirmClassification({
        batch_id: confirmation.batch_id,
        run_id: confirmation.run_id,
        expected_progress_revision: confirmation.expected_progress_revision,
        expected_control_revision: confirmation.expected_control_revision,
        selections: selections.filter(
          (selection): selection is NonNullable<typeof selection> =>
            selection !== null,
        ),
      });
      setControlNotice(
        `已确认 ${result.confirmed_item_count} 个资源项，任务将继续执行。`,
      );
    } catch (error) {
      setControlError(resourceIndexClassificationErrorLabel(error));
    }
  }

  return (
    <section
      className="resource-index-activity"
      aria-label="索引任务"
      aria-busy={snapshot.refreshing || busy}
    >
      <div className="resource-index-activity__overview">
        <div className="resource-index-activity__identity">
          <Activity size={16} aria-hidden="true" />
          <strong>索引任务</strong>
          {activities.length > 1 ? (
            <select
              aria-label="选择索引批次"
              value={activity.batch.batch_id}
              onChange={(event) => selectActivity(event.currentTarget.value)}
            >
              {activities.map((item) => (
                <option key={item.batch.batch_id} value={item.batch.batch_id}>
                  {batchLabel(item)}
                </option>
              ))}
            </select>
          ) : (
            <span title={activity.batch.batch_id}>{batchLabel(activity)}</span>
          )}
          <span className="resource-index-activity__state">{state}</span>
          {snapshot.refreshing ? (
            <LoaderCircle
              className="resource-manager__spinner"
              size={14}
              aria-label="正在同步任务状态"
            />
          ) : null}
        </div>

        <div className="resource-index-activity__controls">
          {canPause ? (
            <button
              type="button"
              title="暂停索引"
              aria-label="暂停索引"
              disabled={busy}
              onClick={() => void controlActivity("pause")}
              {...effectAttributes("press_feedback")}
            >
              <Pause size={16} aria-hidden="true" />
            </button>
          ) : null}
          {canResume ? (
            <button
              type="button"
              title="继续索引"
              aria-label="继续索引"
              disabled={busy}
              onClick={() => void controlActivity("resume")}
              {...effectAttributes("press_feedback")}
            >
              <Play size={16} aria-hidden="true" />
            </button>
          ) : null}
          {canCancel ? (
            <button
              type="button"
              title={
                control.state === "cancel_requested"
                  ? "重新请求取消索引"
                  : "取消索引"
              }
              aria-label={
                control.state === "cancel_requested"
                  ? "重新请求取消索引"
                  : "取消索引"
              }
              disabled={busy}
              onClick={() => setCancelBatchId(activity.batch.batch_id)}
              {...effectAttributes("press_feedback")}
            >
              <XCircle size={16} aria-hidden="true" />
            </button>
          ) : null}
          <button
            type="button"
            title={expanded ? "收起任务详情" : "展开任务详情"}
            aria-label={expanded ? "收起任务详情" : "展开任务详情"}
            aria-expanded={expanded}
            onClick={() => setExpanded((value) => !value)}
            {...effectAttributes("press_feedback")}
          >
            {expanded ? (
              <ChevronUp size={16} aria-hidden="true" />
            ) : (
              <ChevronDown size={16} aria-hidden="true" />
            )}
          </button>
        </div>
      </div>

      <div className="resource-index-activity__progress-row">
        <div className="resource-index-activity__progress-meter">
          <progress
            aria-label={`索引总进度 ${formatPercent(progressValue)}`}
            max={10_000}
            value={progressValue}
          />
          <strong>{formatPercent(progressValue)}</strong>
        </div>
        <section
          className="resource-index-activity__snapshot-summary"
          aria-label="当前刷新快照汇总"
        >
          <span>
            {aggregate.completedCount}/{aggregate.totalCount} 个资源包完成
          </span>
          <span>运行 {aggregate.activeCount}</span>
          <span>等待 {aggregate.waitingCount}</span>
          <span>失败 {aggregate.failedCount}</span>
          <span>取消 {aggregate.cancelledCount}</span>
        </section>
        <span title={progress.current_entry_id ?? undefined}>
          当前资源包：{entryName(progress.current_entry_id, entryNames)}
        </span>
        <span>
          已持续：
          {formatDuration(
            (resourceIndexActivityIsLive(activity)
              ? nowUnixMs
              : progress.updated_at_unix_ms) -
              activity.batch.created_at_unix_ms,
          )}
        </span>
      </div>

      {waitingReason !== null && waitingIsPassive ? (
        <div className="resource-index-activity__waiting">
          <Clock3 size={15} aria-hidden="true" />
          <span>{waitingReason}</span>
        </div>
      ) : null}

      {waitingReason === null || waitingIsPassive ? null : (
        <div className="resource-index-activity__feedback">
          <span>
            <AlertTriangle size={15} aria-hidden="true" />
            {waitingReason}
            {currentRun?.next_retry_at_unix_ms === null ||
            currentRun?.next_retry_at_unix_ms === undefined
              ? ""
              : `；预计 ${formatTime(currentRun.next_retry_at_unix_ms)} 再次尝试`}
          </span>
        </div>
      )}

      {exactErrorPath === undefined && !stageModelCallsExhausted ? null : (
        <div className="resource-index-activity__feedback">
          {exactErrorPath === undefined ? null : (
            <span className="resource-index-activity__error-path" role="alert">
              <AlertTriangle size={15} aria-hidden="true" />
              错误位置：{exactErrorPath}
            </span>
          )}
          {stageModelCallsExhausted ? (
            <span role="alert">
              <AlertTriangle size={15} aria-hidden="true" />
              本阶段模型调用已达 {exhaustedModelCallLimit}
              {" 次；请在资源列表勾选后使用“重新索引所选”决定是否继续"}
            </span>
          ) : null}
        </div>
      )}

      <section
        className="resource-index-activity__packages"
        aria-label="资源包任务进度"
      >
        <header>
          <strong>资源包进度</strong>
          <span>
            {packageGroups.length} 个资源包
            {itemProgressTotalCount === 0
              ? ""
              : ` · 资源项进度显示 ${itemProgressWindow.length} / 共 ${itemProgressTotalCount}`}
            {pendingConfirmationTotal === 0
              ? ""
              : ` · ${pendingConfirmationTotal} 个资源项待确认`}
          </span>
        </header>
        {packageGroups.length === 0 ? (
          <p>当前刷新快照中没有资源包进度。</p>
        ) : (
          <ul>
            {packageGroups.map((group) => {
              const { run, checkpoint, confirmation, items } = group;
              const runProgressValue = clampBasisPoints(
                run.progress_basis_points,
              );
              const runFeedback = resourceIndexRunFeedbackLabel(activity, run);
              const stage = resourceIndexStageLabel(run);
              return (
                <li
                  className="resource-index-activity__package"
                  data-index-stage={stage.id}
                  key={run.run_id}
                >
                  <div className="resource-index-activity__package-summary">
                    <div className="resource-index-activity__package-name">
                      <strong title={run.entry_id}>
                        {entryName(run.entry_id, entryNames)}
                      </strong>
                      <span>
                        {stage.label}
                        {items.length === 0
                          ? ""
                          : ` · ${items.length} 个资源项`}
                      </span>
                    </div>
                    <span
                      className="resource-index-activity__package-state"
                      data-status={run.status}
                    >
                      {resourceIndexRunProgressLabel(run)}
                    </span>
                    <div className="resource-index-activity__package-progress">
                      <progress
                        aria-label={`${entryName(run.entry_id, entryNames)} 进度 ${formatPercent(runProgressValue)}`}
                        max={10_000}
                        value={runProgressValue}
                      />
                      <span>{formatPercent(runProgressValue)}</span>
                    </div>
                    <div className="resource-index-activity__package-stage">
                      <span>{resourceIndexCurrentStageLabel(run)}</span>
                      <span>{runStepLabel(run)}</span>
                    </div>
                    <div className="resource-index-activity__package-runtime">
                      <span>
                        {modelCallLabel(run, checkpoint, stage1DirectRun)}
                      </span>
                      {runFeedback === null ? null : <span>{runFeedback}</span>}
                    </div>
                  </div>

                  {items.length === 0 ? null : (
                    <section
                      className="resource-index-activity__items"
                      aria-label={
                        confirmation === null ? "资源项进度" : "待确认资源分类"
                      }
                    >
                      <header>
                        <strong>资源项</strong>
                        <span>
                          {confirmation === null
                            ? "按当前刷新快照显示"
                            : `${confirmation.items.length} 项等待分类确认`}
                        </span>
                      </header>
                      <ul>
                        {items.map((item) => {
                          const itemProgressValue = clampBasisPoints(
                            item.progress?.progress_basis_points ?? 0,
                          );
                          const itemStatus =
                            resourceIndexPackageItemStatus(item);
                          const itemStage =
                            item.progress?.current_stage_label ||
                            (item.confirmationItem === null
                              ? "等待执行"
                              : "等待确认分类处理流程");
                          const itemDescription =
                            resourceIndexPackageItemDescription(item);
                          const selectionKey = confirmationItemKey(
                            run.run_id,
                            item.itemId,
                          );
                          return (
                            <li key={item.key}>
                              <div className="resource-index-activity__item-name">
                                <strong title={item.itemId}>
                                  {item.displayName}
                                </strong>
                                {itemDescription === null ? null : (
                                  <span title={itemDescription}>
                                    {itemDescription}
                                  </span>
                                )}
                              </div>
                              <span
                                className="resource-index-activity__item-state"
                                data-status={
                                  item.progress?.status ?? "confirmation"
                                }
                              >
                                {itemStatus}
                              </span>
                              <div className="resource-index-activity__item-progress">
                                <progress
                                  aria-label={`${item.itemId} 进度 ${formatPercent(itemProgressValue)}`}
                                  max={10_000}
                                  value={itemProgressValue}
                                />
                                <span>{formatPercent(itemProgressValue)}</span>
                              </div>
                              <span className="resource-index-activity__item-stage">
                                {itemStage}
                              </span>
                              {item.confirmationItem === null ||
                              confirmation === null ? null : (
                                <label>
                                  <span>
                                    分类处理流程 · 置信度{" "}
                                    {formatPercent(
                                      item.confirmationItem
                                        .confidence_basis_points,
                                    )}
                                  </span>
                                  <select
                                    aria-label={`${item.displayName} 分类处理流程`}
                                    value={
                                      classificationSelections[selectionKey] ??
                                      ""
                                    }
                                    disabled={busy}
                                    onChange={(event) =>
                                      setClassificationSelections(
                                        (current) => ({
                                          ...current,
                                          [selectionKey]:
                                            event.currentTarget.value,
                                        }),
                                      )
                                    }
                                  >
                                    <option value="" disabled>
                                      请选择分类处理流程
                                    </option>
                                    {confirmation.pipeline_options.map(
                                      (option) => (
                                        <option
                                          key={pipelineChoiceKey(option)}
                                          value={pipelineChoiceKey(option)}
                                        >
                                          {pipelineChoiceLabel(option)}
                                        </option>
                                      ),
                                    )}
                                  </select>
                                </label>
                              )}
                              {item.progress?.exact_error_path === null ||
                              item.progress?.exact_error_path ===
                                undefined ? null : (
                                <span className="resource-index-activity__error-path">
                                  {item.progress.exact_error_path}
                                </span>
                              )}
                            </li>
                          );
                        })}
                      </ul>
                      {confirmation === null ? null : (
                        <footer>
                          <span>确认后将按所选管道继续各资源项。</span>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() =>
                              void confirmClassification(confirmation)
                            }
                            {...effectAttributes("press_feedback")}
                          >
                            {snapshot.confirmingRunId === confirmation.run_id
                              ? "正在确认"
                              : "确认并继续"}
                          </button>
                        </footer>
                      )}
                    </section>
                  )}

                  {expanded ? (
                    <div className="resource-index-activity__package-details">
                      <span>
                        {run.next_retry_at_unix_ms === null
                          ? `更新于 ${formatTime(run.updated_at_unix_ms)}`
                          : `预计 ${formatTime(run.next_retry_at_unix_ms)} 再次尝试`}
                      </span>
                      {checkpoint === undefined ||
                      webSearchFailureLabel(checkpoint) === null ? null : (
                        <span>{webSearchFailureLabel(checkpoint)}</span>
                      )}
                      {run.exact_error_path === null ? null : (
                        <span className="resource-index-activity__error-path">
                          {run.exact_error_path}
                        </span>
                      )}
                      {checkpoint === undefined ? null : (
                        <span
                          className="resource-index-activity__checkpoint"
                          title={`${checkpoint.plan_hash} · ${checkpoint.frozen_route.definition_fingerprint}`}
                        >
                          {checkpointPipelineLabel(checkpoint)} ·{" "}
                          {frozenRouteLabel(checkpoint.frozen_route)} · step{" "}
                          {checkpoint.current_action_step_id} · 已完成{" "}
                          {checkpoint.completed_steps} 步
                        </span>
                      )}
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <div className="resource-index-activity__details" hidden={!expanded}>
        <section
          className="resource-index-activity__execution"
          aria-label="索引执行上下文"
        >
          <span
            title={
              activity.pipeline_id === null
                ? undefined
                : `${activity.pipeline_id} · ${activity.pipeline_fingerprint ?? "无冻结指纹"}`
            }
          >
            批次管道：{batchPipelineLabel(activity)}
          </span>
          {currentCheckpoint === null ? (
            <>
              <span>批次路由：{batchRouteLabel(activity)}</span>
              {currentRunIsTerminal ? (
                <>
                  <span>当前执行：任务已结束，无活动模型调用</span>
                  <span>恢复检查点：无需恢复</span>
                </>
              ) : stage1DirectRun ? (
                <>
                  <span>执行方：对话工作台智能体</span>
                  <span>执行详情：请在对话工作台的智能体列表中查看</span>
                </>
              ) : currentRun !== undefined && runHasNotStarted(currentRun) ? (
                <>
                  <span>当前执行：尚未生成模型调用检查点</span>
                  <span>恢复检查点：等待首个可执行节点</span>
                </>
              ) : (
                <>
                  <span>当前执行：模型调用检查点不可用</span>
                  <span>恢复检查点：检查点不可用</span>
                </>
              )}
            </>
          ) : (
            <>
              <span title={currentCheckpoint.plan_hash}>
                冻结管道：{checkpointPipelineLabel(currentCheckpoint)} · 节点{" "}
                {currentCheckpoint.node_id}
              </span>
              <span
                title={currentCheckpoint.frozen_route.definition_fingerprint}
              >
                冻结渠道：{frozenRouteLabel(currentCheckpoint.frozen_route)}
              </span>
              <span>本任务沿用创建时冻结的模型；修改模型只影响新任务</span>
              {currentRunIsTerminal ? (
                <span title={currentCheckpoint.step_id}>
                  最后持久模型状态：
                  {retainedInvocationReceiptLabel(
                    currentCheckpoint.invocation_phase,
                  )}
                </span>
              ) : (
                <>
                  <span title={currentCheckpoint.current_action_step_id}>
                    当前执行：{currentActionLabel(currentCheckpoint)}
                  </span>
                  {currentSearchFailureLabel === null ? null : (
                    <span>{currentSearchFailureLabel}</span>
                  )}
                  {currentCheckpoint.invocation_matches_current_action ? null : (
                    <span title={currentCheckpoint.step_id}>
                      上一模型回执：
                      {retainedInvocationReceiptLabel(
                        currentCheckpoint.invocation_phase,
                      )}
                    </span>
                  )}
                </>
              )}
              <span title={currentCheckpoint.current_action_step_id}>
                恢复检查点：run {currentCheckpoint.run_id} · step{" "}
                {currentCheckpoint.current_action_step_id} · 已完成{" "}
                {currentCheckpoint.completed_steps} 步
              </span>
            </>
          )}
        </section>
      </div>

      {resourceIndexActivityTerminalStatus(activity) === null &&
      (control.state === "pause_requested" || control.state === "paused") ? (
        <p className="resource-index-activity__pause-note">
          {control.state === "paused"
            ? "任务已停在确定点；继续后将从最近已提交的资源项或完整聚合单元开始。"
            : "正在等待当前资源项或完整聚合单元形成确定点，随后暂停。"}
        </p>
      ) : null}

      {cancelBatchId === activity.batch.batch_id ? (
        <div
          className="resource-index-activity__cancel-confirmation"
          role="alertdialog"
          aria-label="确认取消索引任务"
        >
          <span>取消后不会发布未完成的索引结果，确定取消这个批次吗？</span>
          <button
            type="button"
            disabled={busy}
            onClick={() => setCancelBatchId(null)}
            {...effectAttributes("press_feedback")}
          >
            返回
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={() => void controlActivity("cancel")}
            {...effectAttributes("press_feedback")}
          >
            确认取消
          </button>
        </div>
      ) : null}

      {controlError === null ? null : (
        <p className="resource-index-activity__notice" role="alert">
          {controlError}
        </p>
      )}
      {snapshot.error === null || snapshot.error === controlError ? null : (
        <p className="resource-index-activity__notice" role="alert">
          {snapshot.error}
        </p>
      )}
      {controlNotice === null ? null : (
        <p className="resource-index-activity__notice" aria-live="polite">
          {controlNotice}
        </p>
      )}
    </section>
  );
}

export function resourceIndexControlErrorLabel(error: unknown): string {
  if (!(error instanceof DesktopRuntimeError)) {
    return "索引任务控制未完成，请稍后重试";
  }
  switch (error.code) {
    case "resource.manager_catalog_stale":
      return "任务状态已变化，正在同步最新状态后请重试";
    case "resource.manager_storage_unavailable":
      return "索引存储暂时不可用，请稍后重试";
    case "resource.manager_storage_integrity_failed":
      return "索引任务状态不一致，已保留当前任务快照，请同步后重试";
    default:
      return `索引任务控制未完成（${error.code}）`;
  }
}

export function resourceIndexClassificationErrorLabel(error: unknown): string {
  if (!(error instanceof DesktopRuntimeError)) {
    return "分类确认未完成，请根据最新任务状态重试";
  }
  switch (error.code) {
    case "resource.manager_catalog_stale":
      return "分类状态已变化，已保留当前选择；同步最新状态后请重试";
    case "resource.manager_storage_unavailable":
      return "索引存储暂时不可用，分类确认尚未完成，请稍后重试";
    case "resource.manager_storage_integrity_failed":
      return "索引任务状态不一致，分类确认尚未完成，请先同步任务状态";
    default:
      return `分类确认未完成（${error.code}）`;
  }
}

export function resourceIndexActivityStateLabel(
  activity: ResourceManagerIndexBatchActivity,
): string {
  const terminalStatus = resourceIndexActivityTerminalStatus(activity);
  if (terminalStatus !== null) {
    const terminalLabels = {
      completed: "已完成",
      failed: "失败",
      cancelled: "已取消",
    } as const;
    return terminalLabels[terminalStatus];
  }
  switch (activity.progress.control.state) {
    case "pause_requested":
      return "正在安全暂停";
    case "paused":
      return "已暂停";
    case "cancel_requested":
      return "正在取消";
    case "cancelled":
      return "已取消";
    case "committing":
      return "正在提交";
    case "active":
      break;
  }
  const labels = {
    queued: "排队中",
    running: "运行中",
    waiting_for_channel: "等待执行条件",
    completed: "已完成",
    failed: "失败",
    cancelled: "已取消",
  } as const;
  return labels[activity.progress.status];
}

export function resourceIndexRunProgressLabel(
  run: ResourceManagerIndexRunProgress,
): string {
  const labels = {
    queued: "排队中",
    running: "运行中",
    waiting_for_channel: "等待中",
    completed: "已完成",
    failed: "失败",
    cancelled: "已取消",
  } as const;
  return labels[run.status];
}

function resourceIndexRunFeedbackLabel(
  activity: ResourceManagerIndexBatchActivity,
  run: ResourceManagerIndexRunProgress,
): string | null {
  if (
    activity.progress.control.state === "paused" ||
    activity.progress.control.state === "cancelled"
  ) {
    return null;
  }
  if (run.status === "completed" || run.status === "cancelled") return null;
  const code =
    run.status === "failed"
      ? run.last_feedback_code
      : (run.waiting_reason ?? run.last_feedback_code);
  return resourceIndexFeedbackLabel(code);
}

export function resourceIndexFeedbackLabel(
  value: string | null,
): string | null {
  if (value === null) return null;
  const labels: Readonly<Record<string, string>> = {
    "resource.index.active": "索引批次已恢复",
    "resource.index_queued": "等待资源索引执行器",
    "resource.index_waiting": "等待资源索引执行器",
    "resource.index_waiting_for_channel": "等待可用模型渠道",
    "resource.index_waiting_for_confirmation": "等待确认资源项分类",
    "resource.index_classification_confirmed": "分类已确认，等待继续执行",
    "resource.index_waiting_for_worker": "等待资源索引执行器继续任务",
    "resource.index_waiting_for_default_model": "等待配置默认模型",
    "resource.index_waiting_for_bound_model": "等待指定模型恢复可用",
    "resource.index_waiting_for_route_catalog": "正在等待对话工作台返回模型列表",
    "resource.index_attempt_running": "索引节点正在运行",
    "resource.index_invocation_resuming": "正在从最近确定检查点继续",
    "resource.index_execution_interrupted": "上次运行中断，等待从检查点恢复",
    "resource.index_recovery_pending": "正在恢复上次未完成的索引任务",
    "resource.index_pause_requested": "正在到达安全暂停点",
    "resource.index_pausing": "正在到达安全暂停点",
    "resource.index_paused": "已在检查点暂停",
    "resource.index_resumed": "索引批次已继续",
    "resource.index_cancel_requested": "正在安全取消",
    "resource.index_cancelled": "任务已取消，未发布未完成结果",
    "resource.index_committing": "正在验证并提交完整索引",
    "resource.index_llm_submit_failed": "模型请求暂未送达，等待重试",
    "resource.index_llm_poll_failed": "模型连接暂时中断，等待重连",
    "resource.index_model_still_processing":
      "模型正在生成完整输出，完成后会自动更新",
    "resource.index_model_invocation_timed_out":
      "模型任务超过本次调用总时限，系统将按本阶段重试预算继续处理",
    "resource.index_external_evidence_still_processing":
      "外部信息正在处理中，完成后会自动更新",
    "resource.index_external_evidence_invocation_timed_out":
      "外部信息任务超过本次调用总时限，系统将按本阶段重试预算继续处理",
    "resource.index_llm_timeout": "模型响应超时，等待重试",
    "resource.index_llm_execution_failed": "模型执行失败，等待重试",
    "resource.index_llm_cancelled": "模型任务中止，等待重试",
    "resource.index_model_output_budget_exhausted":
      "模型的推理耗尽了输出额度，未生成可索引正文",
    "resource.index_llm_output_invalid": "模型返回内容未通过字段协议校验",
    "resource.index_accepted_invocation_not_found":
      "已接收的模型任务在重启后无法恢复；为避免重复计费，系统已停止自动重提",
    "resource.index_ambiguous_submission_not_found":
      "模型任务在提交回执前中断；为避免重复计费，系统已停止自动重提",
    "resource.index_llm_route_unresolved": "指定模型当前无法解析",
    "resource.index_llm_route_mismatch": "模型渠道与任务快照不一致",
    "resource.index_session_interrupted": "模型连接会话中断，正在恢复",
    "resource.index_worker_shutdown": "索引执行器已停止，等待恢复",
    "resource.index_credential_unavailable": "资源凭证暂不可用，等待重试",
    "resource.index_write_failed": "凭证写入暂未完成，等待重试",
    "resource.index_storage_unavailable": "索引存储暂不可用",
    "resource.index_completed": "索引已完整写入",
    "resource.index_completed_with_gaps":
      "索引文档已写入，但仍有当前索引深度未能确认的字段",
    "resource.index_source_changed": "资源已变化，本次索引已停止",
    "resource.index_source_entry_limit_exceeded":
      "资源条目超过单次安全扫描上限，尚未调用模型",
    "resource.index_source_depth_limit_exceeded":
      "资源目录层级超过单次安全扫描上限，尚未调用模型",
  };
  return (
    labels[value] ??
    (value.startsWith("resource.") ? `状态代码：${value}` : value)
  );
}

function resourceIndexControlDispositionLabel(
  disposition: ResourceManagerIndexControlDisposition,
): string {
  const labels: Readonly<
    Record<ResourceManagerIndexControlDisposition, string>
  > = {
    applied: "操作已生效",
    pending_worker_checkpoint: "操作已保存，正在等待安全检查点",
    already_applied: "任务已经处于该状态",
    commit_in_progress: "完整索引正在提交，本阶段不可中断",
  };
  return labels[disposition];
}

export function resourceIndexControlResultLabel(
  result: ResourceManagerIndexControlResult,
): string {
  if (result.disposition === "already_applied") {
    const terminalLabels = {
      completed: "任务已经完成，本次操作未重复执行",
      failed: "任务已经失败，本次操作未重复执行",
      cancelled: "任务已经取消，本次操作未重复执行",
    } as const;
    const terminalLabel =
      result.progress.status === "completed" ||
      result.progress.status === "failed" ||
      result.progress.status === "cancelled"
        ? terminalLabels[result.progress.status]
        : null;
    if (terminalLabel !== null) return terminalLabel;
  }
  return resourceIndexControlDispositionLabel(result.disposition);
}

export function aggregateResourceIndexSnapshot(
  activity: ResourceManagerIndexBatchActivity,
): ResourceIndexSnapshotAggregate {
  const { progress, run_progress: runs } = activity;
  if (runs.length === 0 || runs.length !== progress.total_count) {
    return {
      totalCount: progress.total_count,
      completedCount: progress.completed_count,
      failedCount: progress.failed_count,
      cancelledCount: progress.cancelled_count,
      activeCount: progress.active_count,
      waitingCount: progress.waiting_count,
      progressBasisPoints: clampBasisPoints(progress.progress_basis_points),
    };
  }

  let completedCount = 0;
  let failedCount = 0;
  let cancelledCount = 0;
  let activeCount = 0;
  let waitingCount = 0;
  let progressBasisPoints = 0;
  for (const run of runs) {
    progressBasisPoints += clampBasisPoints(run.progress_basis_points);
    switch (run.status) {
      case "completed":
        completedCount += 1;
        break;
      case "failed":
        failedCount += 1;
        break;
      case "cancelled":
        cancelledCount += 1;
        break;
      case "running":
        activeCount += 1;
        break;
      case "queued":
      case "waiting_for_channel":
        waitingCount += 1;
        break;
    }
  }
  return {
    totalCount: runs.length,
    completedCount,
    failedCount,
    cancelledCount,
    activeCount,
    waitingCount,
    progressBasisPoints: Math.round(progressBasisPoints / runs.length),
  };
}

function sortedRunProgress(
  activity: ResourceManagerIndexBatchActivity,
): ResourceManagerIndexRunProgress[] {
  const priority = {
    running: 0,
    waiting_for_channel: 1,
    failed: 2,
    queued: 3,
    cancelled: 4,
    completed: 5,
  } as const;
  return [...activity.run_progress].sort(
    (left, right) =>
      priority[left.status] - priority[right.status] ||
      right.updated_at_unix_ms - left.updated_at_unix_ms,
  );
}

function resourceIndexPackageGroups(
  activity: ResourceManagerIndexBatchActivity,
): ResourceIndexPackageGroup[] {
  const progressByRun = new Map<string, ResourceManagerIndexItemProgress[]>();
  for (const item of activity.item_progress ?? []) {
    const items = progressByRun.get(item.run_id) ?? [];
    items.push(item);
    progressByRun.set(item.run_id, items);
  }
  const confirmationByRun = new Map(
    activity.pending_classification_confirmations.map((confirmation) => [
      confirmation.run_id,
      confirmation,
    ]),
  );
  const checkpoints = new Map(
    activity.run_checkpoints.map((checkpoint) => [
      checkpoint.run_id,
      checkpoint,
    ]),
  );

  return sortedRunProgress(activity).map((run) => {
    const confirmation = confirmationByRun.get(run.run_id) ?? null;
    const items = new Map<string, ResourceIndexPackageItem>();
    for (const progress of progressByRun.get(run.run_id) ?? []) {
      const opaqueId = progress.item_id?.trim() || null;
      const key =
        opaqueId === null ? `ordinal:${progress.ordinal}` : `id:${opaqueId}`;
      const fallbackName = `资源项 ${progress.ordinal + 1}`;
      items.set(key, {
        key,
        itemId: opaqueId ?? fallbackName,
        displayName: progress.display_name.trim() || opaqueId || fallbackName,
        progress,
        confirmationItem: null,
      });
    }
    for (const confirmationItem of confirmation?.items ?? []) {
      const key = `id:${confirmationItem.item_id}`;
      const existing = items.get(key);
      items.set(
        key,
        existing === undefined
          ? {
              key,
              itemId: confirmationItem.item_id,
              displayName: confirmationItem.item_id,
              progress: null,
              confirmationItem,
            }
          : { ...existing, confirmationItem },
      );
    }
    return {
      run,
      checkpoint: checkpoints.get(run.run_id),
      confirmation,
      items: [...items.values()].sort((left, right) => {
        const leftOrdinal = left.progress?.ordinal ?? Number.MAX_SAFE_INTEGER;
        const rightOrdinal = right.progress?.ordinal ?? Number.MAX_SAFE_INTEGER;
        return (
          leftOrdinal - rightOrdinal ||
          left.displayName.localeCompare(right.displayName, "zh-CN")
        );
      }),
    };
  });
}

function resourceIndexPackageItemStatus(
  item: ResourceIndexPackageItem,
): string {
  if (item.confirmationItem !== null) return "等待分类确认";
  if (item.progress === null) return "等待进度快照";
  const labels: Readonly<
    Record<ResourceManagerIndexRunProgress["status"], string>
  > = {
    queued: "排队中",
    running: "运行中",
    waiting_for_channel: "等待中",
    completed: "已完成",
    failed: "失败",
    cancelled: "已取消",
  };
  return labels[item.progress.status];
}

function resourceIndexPackageItemDescription(
  item: ResourceIndexPackageItem,
): string | null {
  if (item.confirmationItem !== null) return item.confirmationItem.rationale;
  if (item.progress === null) return null;
  const parts = [
    item.progress.relative_path?.trim() || null,
    item.progress.containing_group?.trim()
      ? `归属 ${item.progress.containing_group.trim()}`
      : null,
  ].filter((value): value is string => value !== null);
  return parts.length === 0 ? null : parts.join(" · ");
}

function resourceIndexStageLabel(
  run: ResourceManagerIndexRunProgress,
): Readonly<{ id: string; label: string }> {
  const currentStageId = run.current_stage_id.toLowerCase();
  const id = /^stage[_-]?2/.test(currentStageId)
    ? "stage_2"
    : currentStageId.startsWith("external_resource")
      ? "external"
      : /^stage[_-]?3/.test(currentStageId)
        ? "stage_3"
        : "stage_1";
  const labels: Readonly<Record<string, string>> = {
    stage_1: "第一阶段事实索引",
    stage_2: "第二阶段信息索引",
    external: "外部资源索引",
    external_resource: "外部资源索引",
    stage_3: "资源项数据库构建",
  };
  return { id, label: labels[id] ?? id };
}

function resourceIndexCurrentStageLabel(
  run: ResourceManagerIndexRunProgress,
): string {
  const directStages: Readonly<Record<string, string>> = {
    "resource.stage1_direct.boundary": "识别资源边界",
    "resource.stage1_direct.research": "研究资源事实",
    "resource.stage1_direct.verification": "独立核查事实",
    "resource.stage1_direct.review_ready": "等待人工审核",
  };
  const directStage =
    directStages[run.last_feedback_code ?? ""] ??
    directStages[run.waiting_reason ?? ""];
  return (directStage ?? run.current_stage_label) || "等待执行";
}

function modelCallNumber(
  checkpoint: ResourceManagerIndexRunCheckpointActivity | undefined,
): number | null {
  return checkpoint?.model_call_number ?? null;
}

function modelCallLabel(
  run: ResourceManagerIndexRunProgress,
  checkpoint: ResourceManagerIndexRunCheckpointActivity | undefined,
  stage1DirectRun = false,
): string {
  const call = modelCallNumber(checkpoint);
  if (
    call !== null &&
    checkpoint?.current_action_kind === "llm" &&
    checkpoint.invocation_matches_current_action &&
    !isTerminalRunStatus(run.status)
  ) {
    return `模型调用 ${call}/${run.max_attempts}`;
  }
  if (call !== null) {
    return `模型调用 无活动调用 · 上一回执 ${call}/${run.max_attempts}`;
  }
  if (isTerminalRunStatus(run.status)) return "模型调用 无活动调用";
  if (stage1DirectRun) {
    return runHasNotStarted(run)
      ? "智能体运行 等待启动"
      : "智能体运行 工作台处理中";
  }
  return runHasNotStarted(run)
    ? "模型调用 尚未开始"
    : "模型调用 调用检查点不可用";
}

function webSearchFailureLabel(
  checkpoint: ResourceManagerIndexRunCheckpointActivity,
): string | null {
  if (
    checkpoint.current_action_kind !== "web_search" ||
    checkpoint.web_search_failure_count === null ||
    checkpoint.web_search_failure_limit === null
  ) {
    return null;
  }
  return `事实搜索失败次数 ${checkpoint.web_search_failure_count}/${checkpoint.web_search_failure_limit}`;
}

function runHasNotStarted(run: ResourceManagerIndexRunProgress): boolean {
  return run.status === "queued" && run.attempt_count === 0;
}

function isTerminalRunStatus(
  status: ResourceManagerIndexRunProgress["status"],
): boolean {
  return (
    status === "completed" || status === "failed" || status === "cancelled"
  );
}

function runStepLabel(run: ResourceManagerIndexRunProgress): string {
  return run.total_steps === 0
    ? "执行路径尚未展开"
    : `${run.completed_steps}/${run.total_steps} 步`;
}

function batchPipelineLabel(
  activity: ResourceManagerIndexBatchActivity,
): string {
  if (activity.pipeline_id === null) return "历史索引流程";
  const version =
    activity.pipeline_version === null ? "" : ` v${activity.pipeline_version}`;
  return activity.pipeline_display_name === null
    ? `${activity.pipeline_id}${version}`
    : `${activity.pipeline_display_name} (${activity.pipeline_id}${version})`;
}

function checkpointPipelineLabel(
  checkpoint: ResourceManagerIndexRunCheckpointActivity,
): string {
  return checkpoint.pipeline_display_name === null
    ? `${checkpoint.pipeline_id} v${checkpoint.pipeline_version}`
    : `${checkpoint.pipeline_display_name} (${checkpoint.pipeline_id} v${checkpoint.pipeline_version})`;
}

function frozenRouteLabel(
  route: ResourceManagerIndexFrozenRouteActivity,
): string {
  const selection = {
    legacy: "历史冻结路由",
    default: "默认模型解析结果",
    explicit: "节点指定模型",
  } as const;
  return `${selection[route.selection_kind]} · ${route.channel_id} / ${route.model_id}`;
}

function batchRouteLabel(activity: ResourceManagerIndexBatchActivity): string {
  if (activity.batch_frozen_route !== null) {
    return frozenRouteLabel(activity.batch_frozen_route);
  }
  const labels = {
    legacy_unresolved: "历史任务尚无可验证的冻结路由",
    legacy_frozen: "历史冻结路由信息不可用",
    workbench_managed: "工作台托管",
    awaiting_catalog: "等待模型目录",
    awaiting_default: "等待默认模型",
    awaiting_explicit: "等待指定模型",
    frozen: "冻结路由信息不可用",
  } as const;
  return labels[activity.execution_route_state];
}

function currentActionLabel(
  checkpoint: ResourceManagerIndexRunCheckpointActivity,
): string {
  if (
    checkpoint.current_action_kind === "llm" &&
    checkpoint.invocation_matches_current_action
  ) {
    return invocationPhaseLabel(checkpoint.invocation_phase);
  }
  const labels = {
    llm: "正在准备模型步骤",
    web_search: "正在搜索事实证据",
    commit: "正在保存事实索引",
    dispatch: "正在启动分类处理流程",
  } as const;
  return labels[checkpoint.current_action_kind];
}

function invocationPhaseLabel(
  phase: ResourceManagerIndexRunCheckpointActivity["invocation_phase"],
): string {
  const labels = {
    prepared: "检查点已准备",
    submitting: "正在提交模型任务",
    accepted: "工作台任务已接收，正在等待完整输出",
    terminal_failed: "保留最后失败检查点",
  } as const;
  return labels[phase];
}

function retainedInvocationReceiptLabel(
  phase: ResourceManagerIndexRunCheckpointActivity["invocation_phase"],
): string {
  const labels = {
    prepared: "保留模型准备检查点",
    submitting: "保留模型提交检查点",
    accepted: "模型结果已写入检查点",
    terminal_failed: "保留模型失败回执",
  } as const;
  return labels[phase];
}

function formatDuration(durationMs: number): string {
  const totalSeconds = Math.max(0, Math.floor(durationMs / 1_000));
  const hours = Math.floor(totalSeconds / 3_600);
  const minutes = Math.floor((totalSeconds % 3_600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours} 小时 ${minutes} 分`;
  if (minutes > 0) return `${minutes} 分 ${seconds} 秒`;
  return `${seconds} 秒`;
}

function entryName(
  entryId: string | null,
  entryNames: ReadonlyMap<string, string> | undefined,
): string {
  if (entryId === null) return "等待调度";
  return entryNames?.get(entryId) ?? entryId;
}

function batchLabel(activity: ResourceManagerIndexBatchActivity): string {
  return `${formatTime(activity.batch.created_at_unix_ms)} · ${activity.progress.total_count} 项 · ${resourceIndexActivityStateLabel(activity)}`;
}

function confirmationItemKey(runId: string, itemId: string): string {
  return `${runId}\u0000${itemId}`;
}

function pipelineChoiceKey(
  choice: ResourceManagerIndexClassificationPipelineChoice,
): string {
  return `${choice.pipeline_id}\u0000${choice.pipeline_version}\u0000${choice.classification_id}`;
}

function pipelineChoiceLabel(
  choice: ResourceManagerIndexClassificationPipelineChoice,
): string {
  return `${choice.display_name} (${choice.pipeline_id} v${choice.pipeline_version})`;
}

function clampBasisPoints(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(10_000, Math.round(value)));
}

function formatPercent(value: number): string {
  const percent = value / 100;
  return `${Number.isInteger(percent) ? percent : percent.toFixed(1)}%`;
}

function formatTime(value: number): string {
  return dateTimeFormatter.format(new Date(value));
}
