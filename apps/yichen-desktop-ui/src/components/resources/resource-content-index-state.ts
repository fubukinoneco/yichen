import { useEffect, useRef, useState } from "react";
import { DesktopRuntimeError } from "../../core/desktop-runtime-error.js";
import {
  contentIndexTargetKey,
  isContentExecutionRef,
  type ContentIndexAttempt,
  type ContentIndexDefinition,
  type ContentIndexTarget,
  type ContentIndexTaskState,
  type ContentIndexValues,
  type ContentIndexView,
  type ContentOriginalAction,
  type ContentQueueReceipt,
  type ContentReviewSelection,
  type ContentTaskObservations,
  type ObservedContentTask,
  type ResourceContentIndexPort,
} from "./resource-content-index-model.js";

type PackageContent = Readonly<Record<string, ContentIndexView>>;
type PackageIdentity = readonly [
  entryId: string,
  resourceId: number,
  revision: number,
  items: readonly string[],
];
type RunningContentTask = Readonly<{
  target: ContentIndexTarget;
  executionRef: string;
  phase: string;
  error: string | null;
}>;
export const contentIndexErrorText = (cause: unknown) =>
  cause instanceof DesktopRuntimeError
    ? cause.code
    : cause instanceof Error
      ? cause.message
      : String(cause);
const errorText = contentIndexErrorText;
const pendingPhases = new Set([
  "admitted",
  "queued",
  "pending",
  "running",
  "ready",
  "in_progress",
  "submitted",
  "waiting",
  "settling",
  "waiting_dispatch",
  "dispatching",
  "delivered",
]);
const successPhases = new Set(["completed", "review", "pending_review"]);
const isRealTemplate = (id: string) =>
  id.trim() !== "" && id !== "other" && id !== "暂无";
export const waitingTask = (phase: string) => pendingPhases.has(phase);

export const reviewTemplateOptions = (definition: ContentIndexDefinition) =>
  definition.templates.filter(({ id }) => isRealTemplate(id));

export function reviewClassification(
  definition: ContentIndexDefinition,
  candidate: ContentIndexValues,
  approved: ContentIndexValues,
) {
  const field = definition.fields.find(
    ({ summary, template }) => summary === "template" && template === "*",
  );
  // Cells stay as received. The already published subtype can only determine
  // which conditional fields apply when the candidate is still in that class.
  const values =
    field &&
    !Object.hasOwn(candidate, field.id) &&
    Object.hasOwn(approved, field.id)
      ? { ...candidate, [field.id]: approved[field.id]! }
      : candidate;
  const id = field && values[field.id];
  const type =
    typeof id === "string" && isRealTemplate(id)
      ? definition.templates.find((template) => template.id === id)
      : undefined;
  const scope =
    field && type && approved[field.id] === id
      ? { ...approved, ...values }
      : values;
  return { type, values, scope };
}

export function useResourceContentIndex(
  port: ResourceContentIndexPort | undefined,
  packageKey: string,
  {
    observe = true,
    readPublishedCatalog,
  }: Readonly<{
    observe?: boolean;
    readPublishedCatalog?: () => Promise<unknown>;
  }> = {},
) {
  const [definition, setDefinition] = useState<ContentIndexDefinition | null>(
    null,
  );
  const [definitionError, setDefinitionError] = useState<string | null>(null);
  const [packages, setPackages] = useState<
    Readonly<Record<string, PackageContent>>
  >({});
  const [packageErrors, setPackageErrors] = useState<
    Readonly<Record<string, string>>
  >({});
  const [tasks, setTasks] = useState<
    Readonly<Record<string, RunningContentTask>>
  >({});
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [operationError, setOperationError] = useState<string | null>(null);
  const [dispatch, setDispatch] = useState<ContentTaskObservations>();
  const [activityError, setActivityError] = useState<string | null>(null);
  const [activityReady, setActivityReady] = useState(false);
  const [activityRefresh, setActivityRefresh] = useState(0);
  const versions = useRef(new Map<string, number>());
  const packageEpochs = useRef(new Map<string, number>());
  const itemEpochs = useRef(new Map<string, number>());
  const tasksRef = useRef(tasks);
  const dispatchRef = useRef(dispatch);
  const observing = useRef(new Set<string>());
  const mutating = useRef(false);
  tasksRef.current = tasks;
  dispatchRef.current = dispatch;

  async function loadDefinition() {
    if (!port) return;
    try {
      setDefinition(await port.definition());
      setDefinitionError(null);
    } catch (cause) {
      setDefinitionError(`索引字段读取失败：${errorText(cause)}`);
    }
  }

  useEffect(() => {
    if (!port) return;
    let active = true;
    void port.definition().then(
      (value) => {
        if (!active) return;
        setDefinition(value);
        setDefinitionError(null);
      },
      (cause: unknown) => {
        if (active) setDefinitionError(`索引字段读取失败：${errorText(cause)}`);
      },
    );
    return () => {
      active = false;
    };
  }, [port]);

  useEffect(() => {
    if (!observe || !port?.activities) return;
    let live = true;
    let reading = false;
    let timer: number | undefined;
    async function readActivity() {
      if (!live || reading || document.visibilityState === "hidden") return;
      if (timer !== undefined) window.clearTimeout(timer);
      reading = true;
      let nextDelay = 4_000;
      try {
        const value = await port!.activities!();
        if (!live) return;
        setDispatch(value);
        setActivityError(null);
        setActivityReady(true);
        if (
          Object.values(value).some(
            ({ phase }) => waitingTask(phase) && phase !== "delivered",
          )
        )
          nextDelay = 1_500;
      } catch (cause) {
        if (live)
          setActivityError(`资源信息索引任务读回失败：${errorText(cause)}`);
      } finally {
        reading = false;
        if (live) timer = window.setTimeout(readActivity, nextDelay);
      }
    }
    document.addEventListener("visibilitychange", readActivity);
    void readActivity();
    return () => {
      live = false;
      if (timer !== undefined) window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", readActivity);
    };
  }, [observe, port, activityRefresh]);

  function nextVersion(entryId: string) {
    const version = (versions.current.get(entryId) ?? 0) + 1;
    versions.current.set(entryId, version);
    return version;
  }

  useEffect(() => {
    if (!port) return;
    const entries = JSON.parse(packageKey) as PackageIdentity[];
    let active = true;
    // Cache loads don't reconcile the directory. Do not turn view entry or catalog polling into a source scan.
    let next = 0;
    void Promise.all(
      Array.from({ length: Math.min(entries.length, 4) }, async () => {
        while (active && next < entries.length) {
          const [entryId, resourceId] = entries[next++]!;
          const version = nextVersion(entryId);
          try {
            const result = await port.loadPackage(entryId);
            if (active && versions.current.get(entryId) === version) {
              applyPackage(entryId, resourceId, result);
            }
          } catch (cause) {
            if (active && versions.current.get(entryId) === version) {
              setPackageErrors((current) => ({
                ...current,
                [entryId]: errorText(cause),
              }));
            }
          }
        }
      }),
    );
    return () => {
      active = false;
    };
  }, [port, packageKey]);

  function adoptActiveTasks(
    results: readonly (readonly [ContentIndexTarget, ContentIndexView])[],
  ) {
    if (!observe || !port?.status) return;
    const active = results.filter(
      ([, view]) =>
        isContentExecutionRef(view.active_execution_ref) &&
        view.candidate?.execution_ref !== view.active_execution_ref,
    );
    if (active.length === 0) return;
    setTasks((current) => {
      let next = current;
      for (const [target, view] of active) {
        const key = contentIndexTargetKey(target);
        const executionRef = view.active_execution_ref!;
        if (next[key]?.executionRef !== executionRef) {
          next = {
            ...next,
            [key]: { target, executionRef, phase: "admitted", error: null },
          };
        }
      }
      return next;
    });
  }

  function applyPackage(
    entryId: string,
    resourceId: number,
    result: PackageContent,
  ) {
    nextVersion(entryId);
    packageEpochs.current.set(
      entryId,
      (packageEpochs.current.get(entryId) ?? 0) + 1,
    );
    setPackages((current) => ({ ...current, [entryId]: result }));
    setPackageErrors((current) => withoutKey(current, entryId));
    adoptActiveTasks(
      Object.entries(result).map(([itemId, view]) => [
        { entry_id: entryId, resource_id: resourceId, item_id: itemId },
        view,
      ]),
    );
  }

  function applyItem(target: ContentIndexTarget, result: ContentIndexView) {
    nextVersion(target.entry_id);
    const key = contentIndexTargetKey(target);
    itemEpochs.current.set(key, (itemEpochs.current.get(key) ?? 0) + 1);
    setPackages((current) => ({
      ...current,
      [target.entry_id]: {
        ...current[target.entry_id],
        [target.item_id]: result,
      },
    }));
    setPackageErrors((current) => withoutKey(current, target.entry_id));
    adoptActiveTasks([[target, result]]);
  }

  async function refresh(
    targets: readonly ContentIndexTarget[],
    scope: "items" | "packages" = "items",
  ) {
    if (!port || mutating.current) return;
    mutating.current = true;
    setBusy(true);
    setOperationError(null);
    setNotice(null);
    const failures: string[] = [];
    try {
      await loadDefinition();
      if (scope === "packages" && port.refreshPackage) {
        for (const [entryId, resourceId] of new Map(
          targets.map((target) => [target.entry_id, target.resource_id]),
        )) {
          try {
            const value = await port.refreshPackage(entryId);
            applyPackage(entryId, resourceId, value);
          } catch (cause) {
            failures.push(errorText(cause));
          }
        }
      } else {
        for (const target of targets) {
          try {
            applyItem(target, await port.refresh(target));
          } catch (cause) {
            failures.push(errorText(cause));
          }
        }
      }
      if (failures.length > 0)
        setOperationError(
          `未能刷新 ${failures.length} 处索引资料：${failures.join("；")}`,
        );
      else setNotice(targets.length > 0 ? "已刷新索引资料" : "已读取索引字段");
    } finally {
      mutating.current = false;
      setBusy(false);
    }
  }

  async function decide(
    rows: readonly ContentReviewSelection[],
    action: "approve" | "discard",
    skipped = 0,
  ) {
    if (!port || mutating.current || (action === "discard" && !port.discard))
      return false;
    mutating.current = true;
    setBusy(true);
    setOperationError(null);
    setNotice(null);
    const failures: string[] = [];
    let completed = 0;
    try {
      for (const { target, executionRef, edits } of rows) {
        try {
          // Read the exact pending candidate so an old selection is not counted as work done.
          const before = port.load
            ? await port.load(target)
            : (await port.loadPackage(target.entry_id))[target.item_id];
          if (
            before?.candidate?.execution_ref !== executionRef ||
            (action === "approve" && before.candidate.stale)
          ) {
            if (before) applyItem(target, before);
            throw new Error("待审结果已失配");
          }
          const result =
            action === "approve"
              ? await port.approve(target, executionRef, edits)
              : await port.discard!(target, executionRef);
          applyItem(target, result);
          if (
            result.candidate ||
            (action === "approve"
              ? !result.published
              : result.published !== before.published)
          ) {
            throw new Error("待审处理结果未确认");
          }
          completed += 1;
        } catch (cause) {
          const reason = errorText(cause);
          failures.push(
            reason === "resource.content_index.classification_required"
              ? "未分类，不能批准"
              : reason ===
                  "resource.content_index.published_catalog_refresh_required"
                ? "凭证已发布，但目录校准未确认；请刷新目录，不要重复批准"
                : reason,
          );
        }
      }
      const feedback: string[] = [];
      if (action === "approve" && completed > 0 && readPublishedCatalog) {
        try {
          await readPublishedCatalog();
        } catch (cause) {
          feedback.push(`批准已保存，资源目录读回失败：${errorText(cause)}`);
        }
      }
      if (completed > 0 || skipped > 0) {
        const summary =
          action === "discard"
            ? `已拒绝 ${completed} 项`
            : completed > 0
              ? `已批准 ${completed} 项`
              : "没有项目获批准";
        setNotice(
          skipped > 0
            ? `${summary}；跳过 ${skipped} 项（未分类或待审结果已失配）`
            : summary,
        );
      }
      if (failures.length > 0)
        feedback.push(`有 ${failures.length} 项未确认：${failures.join("；")}`);
      if (feedback.length > 0) setOperationError(feedback.join("；"));
      return completed > 0 && failures.length === 0;
    } finally {
      mutating.current = false;
      setBusy(false);
    }
  }

  async function startSelection(
    rows: readonly ContentIndexAttempt[],
    skipped: readonly string[],
  ) {
    const submit = port?.startMixedBatch;
    if (!submit || mutating.current || !activityReady || activityError) return;
    const omitted = skipped.length
      ? `跳过 ${skipped.length} 项（${[...new Set(skipped)].join("；")}）。`
      : "";
    if (rows.length === 0) {
      setOperationError(null);
      setNotice(`没有提交信息索引。${omitted}`);
      return;
    }
    await queueContent(() => submit(rows), false, omitted);
  }

  async function reindexReview(rows: readonly ContentReviewSelection[]) {
    const submit = port?.reindexReview;
    if (
      !submit ||
      rows.length === 0 ||
      mutating.current ||
      !activityReady ||
      activityError
    )
      return;
    if (
      rows.some(({ target }) =>
        originalActions(target.entry_id, target.resource_id).some(
          (action) => action.kind === "history",
        ),
      )
    ) {
      setOperationError("请先在资源包上确认旧任务的结果未知，再重新索引。");
      return;
    }
    await queueContent(() => submit(rows), true);
  }

  function originalActions(
    entryId: string,
    resourceId: number,
  ): readonly ContentOriginalAction[] {
    if (!port?.actOnOriginal || activityError) return [];
    return (
      Object.values(dispatch ?? {}).find(
        (task) =>
          task.target.entry_id === entryId &&
          task.target.resource_id === resourceId &&
          task.originals,
      )?.originals ?? []
    );
  }

  async function actOnOriginal(action: ContentOriginalAction) {
    if (
      !port?.actOnOriginal ||
      mutating.current ||
      !activityReady ||
      activityError
    )
      return;
    mutating.current = true;
    setBusy(true);
    setOperationError(null);
    setNotice(null);
    try {
      await port.actOnOriginal(action);
      setNotice(
        action.kind === "reconcile"
          ? "已请求核对原任务，未提交新任务。"
          : "旧任务结果仍未知。已记录确认，可以另行选择项目发起索引。",
      );
    } catch (cause) {
      setOperationError(`原任务状态未确认：${errorText(cause)}`);
    } finally {
      setActivityReady(false);
      setActivityRefresh((version) => version + 1);
      mutating.current = false;
      setBusy(false);
    }
  }

  async function queueContent(
    submit: () => Promise<ContentQueueReceipt>,
    keepPending: boolean,
    omitted = "",
  ) {
    mutating.current = true;
    setBusy(true);
    setOperationError(null);
    setNotice(null);
    try {
      const { queued, skipped, packages } = await submit();
      setNotice(
        (queued > 0
          ? `已登记 ${packages} 个包、${queued} 项；跳过 ${skipped} 项。${keepPending ? "新结果收齐前保留原候选。" : ""}`
          : `没有项目入队（跳过 ${skipped} 项）。`) + omitted,
      );
    } catch (cause) {
      setOperationError(
        `信息索引排队未确认，请先核对任务状态：${errorText(cause)}`,
      );
    } finally {
      setActivityReady(false);
      setActivityRefresh((version) => version + 1);
      mutating.current = false;
      setBusy(false);
    }
  }

  useEffect(() => {
    if (!observe || !port?.status || !dispatch) return;
    // The host reports delivery; a matching item read makes it visible in the review table.
    setTasks((current) => {
      const next = { ...current };
      let changed = false;
      for (const [key, task] of Object.entries(dispatch)) {
        const previous = current[key];
        if (
          task.phase !== "delivered" ||
          !task.executionRef ||
          (previous?.executionRef === task.executionRef &&
            previous.phase !== "unconfirmed") ||
          (previous && waitingTask(previous.phase)) ||
          packages[task.target.entry_id]?.[task.target.item_id]?.candidate
            ?.execution_ref === task.executionRef
        )
          continue;
        next[key] = { ...task, executionRef: task.executionRef };
        changed = true;
      }
      return changed ? next : current;
    });
  }, [dispatch, observe, packages, port]);

  async function readTask(
    key: string,
    task: RunningContentTask,
    isCurrent = () => true,
  ) {
    if (!port?.status || observing.current.has(key)) return;
    observing.current.add(key);
    let phase: ContentIndexTaskState = { phase: "unconfirmed" };
    try {
      const { target } = task;
      phase = await port.status(target, task.executionRef);
      if (!isCurrent()) return;
      // A formatting retry is a new standard Task, not a changed outcome for
      // the old one. Rebind before matching the new receipt to its candidate.
      const next = phase.next_execution_ref;
      if (isContentExecutionRef(next) && next !== task.executionRef) {
        setTasks((current) =>
          current[key]?.executionRef !== task.executionRef
            ? current
            : {
                ...current,
                [key]: {
                  target,
                  executionRef: next,
                  phase: "admitted",
                  error: null,
                },
              },
        );
        return;
      }
      if (successPhases.has(phase.phase)) {
        const packageEpoch = packageEpochs.current.get(target.entry_id);
        const itemEpoch = itemEpochs.current.get(key);
        const view = port.load
          ? await port.load(target)
          : (await port.loadPackage(target.entry_id))[target.item_id];
        if (!isCurrent()) return;
        if (
          mutating.current ||
          packageEpochs.current.get(target.entry_id) !== packageEpoch ||
          itemEpochs.current.get(key) !== itemEpoch
        ) {
          phase = { phase: "settling" };
        } else if (view) {
          if (
            view.candidate &&
            view.candidate.execution_ref !== task.executionRef
          ) {
            phase = {
              phase: "unconfirmed",
              error_code: "候选未关联到本次回执",
            };
          } else {
            applyItem(target, view);
            const delivery = dispatchRef.current?.[key];
            if (
              view.candidate ||
              (delivery?.phase === "delivered" &&
                delivery.executionRef === task.executionRef)
            ) {
              phase = { phase: "received" };
            } else
              phase = {
                phase: "unconfirmed",
                error_code: "未读回同号待审结果",
              };
          }
        } else
          phase = {
            phase: "unconfirmed",
            error_code: "资源项的索引状态未读回",
          };
      }
      setTasks((current) => {
        const latest = current[key];
        const error =
          [phase.error_code, phase.error_detail].filter(Boolean).join(": ") ||
          null;
        if (
          latest?.executionRef !== task.executionRef ||
          (latest.phase === phase.phase && latest.error === error)
        )
          return current;
        return { ...current, [key]: { ...task, phase: phase.phase, error } };
      });
    } catch (cause) {
      if (!isCurrent()) return;
      setTasks((current) =>
        current[key]?.executionRef !== task.executionRef
          ? current
          : {
              ...current,
              [key]: { ...task, phase: "unconfirmed", error: errorText(cause) },
            },
      );
    } finally {
      observing.current.delete(key);
    }
  }

  const hasWaitingTasks = Object.values(tasks).some((task) =>
    waitingTask(task.phase),
  );
  useEffect(() => {
    if (!observe || !port?.status || !hasWaitingTasks) return;
    let active = true;
    const tick = () => {
      if (document.visibilityState === "hidden") return;
      for (const [key, task] of Object.entries(tasksRef.current)) {
        if (waitingTask(task.phase)) void readTask(key, task, () => active);
      }
    };
    tick();
    const timer = window.setInterval(tick, 1_500);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [port, observe, hasWaitingTasks]);

  const shownTasks: Readonly<
    Record<string, RunningContentTask | ObservedContentTask>
  > = {
    ...tasks,
    ...Object.fromEntries(
      Object.entries(dispatch ?? {}).filter(([key, task]) => {
        const local = tasks[key];
        if (!local) return true;
        // A queue failure is not a receipt for a newer task just accepted on the same row.
        if (task.queue)
          return !finishedTask(task.phase) || finishedTask(local.phase);
        if (task.executionRef !== local.executionRef) return true;
        if (
          task.phase === "historical_unconfirmed" ||
          task.phase === "unconfirmed"
        )
          return true;
        if (task.phase === "settling" && local.phase === "unconfirmed")
          return true;
        return (
          (task.phase === "failed" || task.phase === "rejected") &&
          !finishedTask(local.phase)
        );
      }),
    ),
  };

  function packageTaskInProgress(target: ContentIndexTarget): boolean {
    return Object.values(shownTasks).some((task) => {
      if (
        task.target.entry_id !== target.entry_id ||
        task.target.resource_id !== target.resource_id
      )
        return false;
      if (
        task.phase === "delivered" &&
        task.executionRef ===
          packages[target.entry_id]?.[task.target.item_id]?.candidate
            ?.execution_ref
      ) {
        return false;
      }
      return waitingTask(task.phase) || task.phase === "unconfirmed";
    });
  }

  function indexBlocker(
    target: ContentIndexTarget,
    force: boolean,
  ): string | null {
    const view = packages[target.entry_id]?.[target.item_id];
    if (view === undefined) return "该资源项的索引状态暂未就绪";
    if (view.candidate) return "该资源项有待审查结果";
    const task = shownTasks[contentIndexTargetKey(target)];
    if (task?.phase === "unconfirmed")
      return "本项任务结果未确认，请先核对任务回执";
    if (packageTaskInProgress(target))
      return "该资源包已有未结束或未确认的信息索引任务";
    if (
      originalActions(target.entry_id, target.resource_id).some(
        ({ kind }) => kind === "history",
      )
    )
      return "请先确认该包原任务的结果未知";
    if (force) return view.published ? null : "该资源项尚无已批准的索引";
    if (!view.published) return null;
    return "该资源项已有批准的索引";
  }

  return {
    definition,
    definitionError,
    packages,
    packageErrors,
    tasks: shownTasks,
    busy,
    notice,
    operationError,
    activityError,
    refresh,
    startSelection,
    refreshActivities: () => setActivityRefresh((version) => version + 1),
    originalActions,
    actOnOriginal,
    indexBlocker,
    packageTaskInProgress,
    canStart: Boolean(port?.status && port.startMixedBatch && port.activities),
    activityReady,
    needsLoanCheck: (target: ContentIndexTarget) => {
      const task = dispatch?.[contentIndexTargetKey(target)];
      return task?.phase === "delivered" && task.loanReleased === false;
    },
    unavailableReason: port?.unavailableReason,
    canDiscard: Boolean(port?.discard),
    canReindexReview: Boolean(port?.reindexReview),
    approve: (rows: readonly ContentReviewSelection[], skipped = 0) =>
      decide(rows, "approve", skipped),
    discard: (row: ContentReviewSelection) => decide([row], "discard"),
    rejectSelected: (rows: readonly ContentReviewSelection[]) =>
      decide(rows, "discard"),
    reindexReview,
    status: (target: ContentIndexTarget) => {
      const key = contentIndexTargetKey(target);
      const task = shownTasks[key];
      if (!task?.executionRef) return Promise.resolve();
      const running = { ...task, executionRef: task.executionRef };
      setTasks((current) =>
        current[key]?.executionRef === running.executionRef
          ? current
          : { ...current, [key]: running },
      );
      return readTask(key, running);
    },
    open: (target: ContentIndexTarget, relativeRef: string) => {
      if (!port) return Promise.reject(new Error("索引资料端口不可用"));
      return port.open(target, relativeRef);
    },
  };
}

function withoutKey<T>(object: Readonly<Record<string, T>>, key: string) {
  if (!Object.hasOwn(object, key)) return object;
  const next = { ...object };
  delete next[key];
  return next;
}

export const finishedTask = (phase: string) =>
  [
    "received",
    "failed",
    "rejected",
    "cancelled",
    "canceled",
    "dispatch_failed",
    "not_dispatched",
  ].includes(phase);
export type ResourceContentIndexState = ReturnType<
  typeof useResourceContentIndex
>;
