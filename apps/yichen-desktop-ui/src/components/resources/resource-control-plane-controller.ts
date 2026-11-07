import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type {
  ResourceAttentionDisposition,
  ResourceControlPlaneCursor,
  ResourceControlPlaneDetail,
  ResourceControlPlaneSummary,
  ResourceControlPlaneTaskCursor,
  ResourceReviewSlotKind,
  ResourceReviewSlotState,
  ResourceStage2Session,
  ResourceTaskProjection,
  ResourceTaskStage,
  ResourceTaskState,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";

const PAGE_SIZE = 50;

export type ResourceControlPlaneLoadState =
  | "idle"
  | "loading"
  | "ready"
  | "error";

export type ResourceControlPlaneResourceFilter = Readonly<{
  completion: "all" | "complete" | "incomplete";
  actionRequired: boolean;
  slot: "all" | ResourceReviewSlotKind;
  slotState: "all" | ResourceReviewSlotState;
}>;

export type ResourceControlPlaneTaskFilter = Readonly<{
  stage: "all" | ResourceTaskStage;
  state: "all" | ResourceTaskState;
  attention: "all" | ResourceAttentionDisposition;
}>;

export type ResourceControlPlaneStage2ActionKind =
  | "pause"
  | "resume"
  | "retry"
  | "cancel";

export type ResourceControlPlaneStage2Action = Readonly<{
  kind: ResourceControlPlaneStage2ActionKind;
  nodeId: string | null;
}>;

export const RESOURCE_STAGE2_CANCEL_CONFIRMATION =
  "取消后不会发布未完成的第二阶段结果，确定取消这个任务吗？";

export type ResourceControlPlaneStage2SessionSnapshot = Readonly<{
  sourceId: string;
  sourceRevision: number;
  state: ResourceControlPlaneLoadState;
  session: ResourceStage2Session | null;
  error: string | null;
}>;

export type ResourceControlPlaneStage2ActionState = Readonly<{
  busy: boolean;
  error: string | null;
}>;

export const initialResourceControlPlaneResourceFilter: ResourceControlPlaneResourceFilter =
  {
    completion: "all",
    actionRequired: false,
    slot: "all",
    slotState: "all",
  };

export const initialResourceControlPlaneTaskFilter: ResourceControlPlaneTaskFilter =
  {
    stage: "all",
    state: "all",
    attention: "all",
  };

export type ResourceControlPlaneController = Readonly<{
  ownerId: string | null;
  resourceFilter: ResourceControlPlaneResourceFilter;
  taskFilter: ResourceControlPlaneTaskFilter;
  resources: readonly ResourceControlPlaneSummary[];
  resourceState: ResourceControlPlaneLoadState;
  resourceError: string | null;
  resourceNextCursor: ResourceControlPlaneCursor | null;
  tasks: readonly ResourceTaskProjection[];
  taskState: ResourceControlPlaneLoadState;
  taskError: string | null;
  taskNextCursor: ResourceControlPlaneTaskCursor | null;
  selectedResourceId: number | null;
  selectedDetail: ResourceControlPlaneDetail | null;
  detailState: ResourceControlPlaneLoadState;
  detailError: string | null;
  detailsByResourceId: ReadonlyMap<number, ResourceControlPlaneDetail>;
  summaryByResourceId: ReadonlyMap<number, ResourceControlPlaneSummary>;
  stage2SessionsByTaskId: ReadonlyMap<
    string,
    ResourceControlPlaneStage2SessionSnapshot
  >;
  stage2ActionsByTaskId: ReadonlyMap<
    string,
    ResourceControlPlaneStage2ActionState
  >;
  setResourceFilter: (filter: ResourceControlPlaneResourceFilter) => void;
  setTaskFilter: (filter: ResourceControlPlaneTaskFilter) => void;
  selectResource: (resourceId: number | null) => void;
  loadDetail: (
    resourceId: number,
    force?: boolean,
  ) => Promise<ResourceControlPlaneDetail | null>;
  refreshResources: () => Promise<void>;
  refreshTasks: () => Promise<void>;
  refreshAll: () => Promise<void>;
  loadMoreResources: () => Promise<void>;
  loadMoreTasks: () => Promise<void>;
  loadStage2TaskSession: (
    task: ResourceTaskProjection,
    force?: boolean,
  ) => Promise<ResourceStage2Session | null>;
  runStage2TaskAction: (
    task: ResourceTaskProjection,
    action: ResourceControlPlaneStage2ActionKind,
  ) => Promise<void>;
}>;

function failureText(scope: string, error: unknown): string {
  if (error instanceof DesktopRuntimeError) {
    return `${scope}失败（${error.code}）`;
  }
  return `${scope}失败`;
}

function mergeResources(
  current: readonly ResourceControlPlaneSummary[],
  next: readonly ResourceControlPlaneSummary[],
): ResourceControlPlaneSummary[] {
  const merged = new Map(current.map((entry) => [entry.resource_id, entry]));
  for (const entry of next) merged.set(entry.resource_id, entry);
  return [...merged.values()].sort(
    (left, right) =>
      right.updated_at_unix_ms - left.updated_at_unix_ms ||
      right.resource_id - left.resource_id,
  );
}

function mergeTasks(
  current: readonly ResourceTaskProjection[],
  next: readonly ResourceTaskProjection[],
): ResourceTaskProjection[] {
  const merged = new Map(current.map((entry) => [entry.task_id, entry]));
  for (const entry of next) merged.set(entry.task_id, entry);
  return [...merged.values()].sort(
    (left, right) =>
      right.updated_at_unix_ms - left.updated_at_unix_ms ||
      right.resource_id - left.resource_id ||
      left.task_id.localeCompare(right.task_id),
  );
}

export function resourceStage2TaskSessionNumber(
  task: ResourceTaskProjection,
): number | null {
  if (
    task.stage !== "stage2" ||
    task.subject.kind !== "item" ||
    task.source_kind !== "stage2_session" ||
    task.source_revision < 1 ||
    !/^[1-9]\d*$/.test(task.source_id)
  ) {
    return null;
  }
  const sessionId = Number(task.source_id);
  return Number.isSafeInteger(sessionId) ? sessionId : null;
}

export function resourceStage2TaskIsPackageRun(
  task: ResourceTaskProjection,
): boolean {
  return (
    task.stage === "stage2" &&
    task.subject.kind === "resource" &&
    task.source_kind === "stage2_package_run" &&
    task.source_revision > 0 &&
    task.source_id.trim().length > 0
  );
}

function resourceStage2SessionMatchesTask(
  task: ResourceTaskProjection,
  session: ResourceStage2Session,
): boolean {
  return (
    task.stage === "stage2" &&
    task.subject.kind === "item" &&
    session.session_id === task.source_id &&
    session.resource_id === task.resource_id &&
    session.item_id === task.subject.item_id &&
    session.revision === task.source_revision
  );
}

export function resourceStage2UniqueFailedNodeId(
  session: ResourceStage2Session,
): string | null {
  const failedNodes = session.nodes.filter(
    (node) => node.status === "failed" && node.writer_run_id !== null,
  );
  return failedNodes.length === 1 ? (failedNodes[0]?.node_id ?? null) : null;
}

export function resourceStage2TaskAction(
  task: ResourceTaskProjection,
  session: ResourceStage2Session | null | undefined,
): ResourceControlPlaneStage2Action | null {
  if (resourceStage2TaskIsPackageRun(task)) {
    if (task.state === "running") return { kind: "pause", nodeId: null };
    if (task.state === "waiting" && task.attention === "user_action") {
      return { kind: "resume", nodeId: null };
    }
    return null;
  }
  if (resourceStage2TaskSessionNumber(task) === null) return null;
  if (task.state === "running") {
    if (
      session !== undefined &&
      (session === null ||
        !resourceStage2SessionMatchesTask(task, session) ||
        session.state !== "running")
    ) {
      return null;
    }
    return { kind: "pause", nodeId: null };
  }
  if (
    task.state === "waiting" &&
    session !== null &&
    session !== undefined &&
    resourceStage2SessionMatchesTask(task, session) &&
    session.state === "paused"
  ) {
    return { kind: "resume", nodeId: null };
  }
  if (
    task.state === "failed" &&
    session !== null &&
    session !== undefined &&
    resourceStage2SessionMatchesTask(task, session) &&
    session.state === "failed"
  ) {
    const nodeId = resourceStage2UniqueFailedNodeId(session);
    return nodeId === null ? null : { kind: "retry", nodeId };
  }
  return null;
}

function resourceStage2TaskCancelAction(
  task: ResourceTaskProjection,
  session: ResourceStage2Session | null | undefined,
): ResourceControlPlaneStage2Action | null {
  if (resourceStage2TaskIsPackageRun(task)) {
    return task.state === "queued" ||
      task.state === "running" ||
      task.state === "waiting"
      ? { kind: "cancel", nodeId: null }
      : null;
  }
  if (resourceStage2TaskSessionNumber(task) === null) return null;
  const expectedSessionState =
    task.state === "queued"
      ? "prepared"
      : task.state === "running"
        ? "running"
        : task.state === "waiting"
          ? "paused"
          : null;
  if (expectedSessionState === null) return null;
  if (
    session !== undefined &&
    (session === null ||
      !resourceStage2SessionMatchesTask(task, session) ||
      session.state !== expectedSessionState)
  ) {
    return null;
  }
  if (task.state === "waiting" && session === undefined) return null;
  return { kind: "cancel", nodeId: null };
}

export function resourceStage2TaskActions(
  task: ResourceTaskProjection,
  session: ResourceStage2Session | null | undefined,
): readonly ResourceControlPlaneStage2Action[] {
  const primary = resourceStage2TaskAction(task, session);
  const cancel = resourceStage2TaskCancelAction(task, session);
  return [primary, cancel].filter(
    (action): action is ResourceControlPlaneStage2Action => action !== null,
  );
}

async function loadExactStage2Session(
  runtime: ResourceManagerRuntimePort,
  task: ResourceTaskProjection,
): Promise<ResourceStage2Session | null> {
  const sessionId = resourceStage2TaskSessionNumber(task);
  if (sessionId === null) return null;
  const result = await runtime.loadStage2Review({
    session_id: sessionId,
    entry_id: null,
    item_id: null,
  });
  return result.session;
}

export async function executeResourceStage2TaskAction({
  task,
  action,
  runtime,
  reloadDetail,
}: Readonly<{
  task: ResourceTaskProjection;
  action: ResourceControlPlaneStage2ActionKind;
  runtime: ResourceManagerRuntimePort;
  reloadDetail: (
    resourceId: number,
  ) => Promise<ResourceControlPlaneDetail | null>;
}>) {
  const detail = await reloadDetail(task.resource_id);
  const latestTask = detail?.tasks.find(
    (entry) => entry.task_id === task.task_id && entry.stage === "stage2",
  );
  if (latestTask === undefined) {
    throw new Error("第二阶段任务已变化，请按最新状态重试");
  }
  if (resourceStage2TaskIsPackageRun(latestTask)) {
    const currentAction = resourceStage2TaskActions(latestTask, undefined).find(
      (candidate) => candidate.kind === action,
    );
    if (currentAction === undefined) {
      throw new Error("第二阶段任务状态已变化，请按最新状态重试");
    }
    const request = {
      package_run_id: latestTask.source_id,
      expected_revision: latestTask.source_revision,
    };
    switch (currentAction.kind) {
      case "pause":
        return runtime.pauseStage2Package(request);
      case "resume":
        return runtime.resumeStage2Package(request);
      case "cancel":
        return runtime.cancelStage2Package(request);
      case "retry":
        throw new Error("资源包父任务不支持直接重试节点");
    }
  }
  const session = await loadExactStage2Session(runtime, latestTask);
  const currentAction =
    session === null
      ? undefined
      : resourceStage2TaskActions(latestTask, session).find(
          (candidate) => candidate.kind === action,
        );
  if (currentAction === undefined) {
    throw new Error("第二阶段任务状态已变化，请按最新状态重试");
  }
  const revisionRequest = {
    session_id: latestTask.source_id,
    expected_revision: latestTask.source_revision,
  };
  switch (currentAction.kind) {
    case "pause":
      return runtime.pauseStage2(revisionRequest);
    case "resume":
      return runtime.resumeStage2(revisionRequest);
    case "retry":
      if (currentAction.nodeId === null) {
        throw new Error("无法唯一确定失败节点，未执行重试");
      }
      return runtime.retryStage2({
        ...revisionRequest,
        node_id: currentAction.nodeId,
      });
    case "cancel":
      return runtime.cancelStage2(revisionRequest);
  }
}

export function useResourceControlPlaneController({
  ownerId,
  runtime,
}: Readonly<{
  ownerId: string | null | undefined;
  runtime: ResourceManagerRuntimePort;
}>): ResourceControlPlaneController {
  const normalizedOwnerId = ownerId?.trim() || null;
  const activeOwnerIdRef = useRef(normalizedOwnerId);
  activeOwnerIdRef.current = normalizedOwnerId;
  const resourceRequestSequenceRef = useRef(0);
  const taskRequestSequenceRef = useRef(0);
  const [resourceFilter, setResourceFilter] =
    useState<ResourceControlPlaneResourceFilter>(
      initialResourceControlPlaneResourceFilter,
    );
  const [taskFilter, setTaskFilter] = useState<ResourceControlPlaneTaskFilter>(
    initialResourceControlPlaneTaskFilter,
  );
  const [resources, setResources] = useState<
    readonly ResourceControlPlaneSummary[]
  >([]);
  const [resourceState, setResourceState] =
    useState<ResourceControlPlaneLoadState>("idle");
  const [resourceError, setResourceError] = useState<string | null>(null);
  const [resourceNextCursor, setResourceNextCursor] =
    useState<ResourceControlPlaneCursor | null>(null);
  const [tasks, setTasks] = useState<readonly ResourceTaskProjection[]>([]);
  const [taskState, setTaskState] =
    useState<ResourceControlPlaneLoadState>("idle");
  const [taskError, setTaskError] = useState<string | null>(null);
  const [taskNextCursor, setTaskNextCursor] =
    useState<ResourceControlPlaneTaskCursor | null>(null);
  const [selectedResourceId, setSelectedResourceId] = useState<number | null>(
    null,
  );
  const selectedResourceIdRef = useRef(selectedResourceId);
  selectedResourceIdRef.current = selectedResourceId;
  const [detailsByResourceId, setDetailsByResourceId] = useState<
    ReadonlyMap<number, ResourceControlPlaneDetail>
  >(() => new Map());
  const [detailState, setDetailState] =
    useState<ResourceControlPlaneLoadState>("idle");
  const [detailError, setDetailError] = useState<string | null>(null);
  const stage2SessionRequestSequencesRef = useRef(new Map<string, number>());
  const [stage2SessionsByTaskId, setStage2SessionsByTaskId] = useState<
    ReadonlyMap<string, ResourceControlPlaneStage2SessionSnapshot>
  >(() => new Map());
  const [stage2ActionsByTaskId, setStage2ActionsByTaskId] = useState<
    ReadonlyMap<string, ResourceControlPlaneStage2ActionState>
  >(() => new Map());

  const requestResources = useCallback(
    async (before: ResourceControlPlaneCursor | null, append: boolean) => {
      if (normalizedOwnerId === null) return;
      const requestSequence = ++resourceRequestSequenceRef.current;
      setResourceState("loading");
      setResourceError(null);
      try {
        const page = await runtime.listControlPlane({
          owner_id: normalizedOwnerId,
          filter: {
            resource_id: null,
            complete:
              resourceFilter.completion === "all"
                ? null
                : resourceFilter.completion === "complete",
            action_required: resourceFilter.actionRequired ? true : null,
            review_states: [],
            review_slots:
              resourceFilter.slot === "all" ||
              resourceFilter.slotState === "all"
                ? []
                : [
                    {
                      slot: resourceFilter.slot,
                      states: [resourceFilter.slotState],
                    },
                  ],
            task_states: [],
            task_stages: [],
            page_size: PAGE_SIZE,
            before,
          },
        });
        if (
          requestSequence !== resourceRequestSequenceRef.current ||
          activeOwnerIdRef.current !== normalizedOwnerId
        ) {
          return;
        }
        setResources((current) =>
          append ? mergeResources(current, page.entries) : page.entries,
        );
        if (!append) setDetailsByResourceId(new Map());
        setResourceNextCursor(page.next_cursor);
        setResourceState("ready");
      } catch (error) {
        if (
          requestSequence !== resourceRequestSequenceRef.current ||
          activeOwnerIdRef.current !== normalizedOwnerId
        ) {
          return;
        }
        setResourceError(failureText("资源状态读取", error));
        setResourceState("error");
      }
    },
    [normalizedOwnerId, resourceFilter, runtime],
  );

  const requestTasks = useCallback(
    async (before: ResourceControlPlaneTaskCursor | null, append: boolean) => {
      if (normalizedOwnerId === null) return;
      const requestSequence = ++taskRequestSequenceRef.current;
      setTaskState("loading");
      setTaskError(null);
      try {
        const page = await runtime.listControlPlaneTasks({
          owner_id: normalizedOwnerId,
          resource_id: null,
          states: taskFilter.state === "all" ? [] : [taskFilter.state],
          stages: taskFilter.stage === "all" ? [] : [taskFilter.stage],
          attention:
            taskFilter.attention === "all" ? [] : [taskFilter.attention],
          page_size: PAGE_SIZE,
          before,
        });
        if (
          requestSequence !== taskRequestSequenceRef.current ||
          activeOwnerIdRef.current !== normalizedOwnerId
        ) {
          return;
        }
        setTasks((current) =>
          append ? mergeTasks(current, page.entries) : page.entries,
        );
        setTaskNextCursor(page.next_cursor);
        setTaskState("ready");
      } catch (error) {
        if (
          requestSequence !== taskRequestSequenceRef.current ||
          activeOwnerIdRef.current !== normalizedOwnerId
        ) {
          return;
        }
        setTaskError(failureText("索引任务投影读取", error));
        setTaskState("error");
      }
    },
    [normalizedOwnerId, runtime, taskFilter],
  );

  const loadDetail = useCallback(
    async (resourceId: number, force = false) => {
      if (normalizedOwnerId === null) return null;
      const cached = detailsByResourceId.get(resourceId) ?? null;
      if (!force && cached !== null) {
        if (selectedResourceIdRef.current === resourceId) {
          setDetailError(null);
          setDetailState("ready");
        }
        return cached;
      }
      if (selectedResourceIdRef.current === resourceId) {
        setDetailState("loading");
        setDetailError(null);
      }
      try {
        const detail = await runtime.loadControlPlaneDetail({
          owner_id: normalizedOwnerId,
          resource_id: resourceId,
        });
        if (activeOwnerIdRef.current !== normalizedOwnerId) return null;
        if (detail === null) {
          if (selectedResourceIdRef.current === resourceId) {
            setDetailError("该资源尚无控制面投影");
            setDetailState("error");
          }
          return null;
        }
        setDetailsByResourceId((current) => {
          const next = new Map(current);
          next.set(resourceId, detail);
          return next;
        });
        if (selectedResourceIdRef.current === resourceId) {
          setDetailState("ready");
        }
        return detail;
      } catch (error) {
        if (activeOwnerIdRef.current !== normalizedOwnerId) return null;
        if (selectedResourceIdRef.current === resourceId) {
          setDetailError(failureText("资源详情读取", error));
          setDetailState("error");
        }
        return null;
      }
    },
    [detailsByResourceId, normalizedOwnerId, runtime],
  );

  const loadStage2TaskSession = useCallback(
    async (task: ResourceTaskProjection, force = false) => {
      if (
        normalizedOwnerId === null ||
        resourceStage2TaskSessionNumber(task) === null
      ) {
        return null;
      }
      const cached = stage2SessionsByTaskId.get(task.task_id);
      const cacheMatches =
        cached?.sourceId === task.source_id &&
        cached.sourceRevision === task.source_revision;
      if (!force && cacheMatches) {
        return cached.session;
      }
      const requestSequence =
        (stage2SessionRequestSequencesRef.current.get(task.task_id) ?? 0) + 1;
      stage2SessionRequestSequencesRef.current.set(
        task.task_id,
        requestSequence,
      );
      setStage2SessionsByTaskId((current) => {
        const next = new Map(current);
        next.set(task.task_id, {
          sourceId: task.source_id,
          sourceRevision: task.source_revision,
          state: "loading",
          session: null,
          error: null,
        });
        return next;
      });
      try {
        const session = await loadExactStage2Session(runtime, task);
        if (
          activeOwnerIdRef.current !== normalizedOwnerId ||
          stage2SessionRequestSequencesRef.current.get(task.task_id) !==
            requestSequence
        ) {
          return null;
        }
        setStage2SessionsByTaskId((current) => {
          const next = new Map(current);
          next.set(task.task_id, {
            sourceId: task.source_id,
            sourceRevision: task.source_revision,
            state: "ready",
            session,
            error: null,
          });
          return next;
        });
        return session;
      } catch (error) {
        if (
          activeOwnerIdRef.current !== normalizedOwnerId ||
          stage2SessionRequestSequencesRef.current.get(task.task_id) !==
            requestSequence
        ) {
          return null;
        }
        setStage2SessionsByTaskId((current) => {
          const next = new Map(current);
          next.set(task.task_id, {
            sourceId: task.source_id,
            sourceRevision: task.source_revision,
            state: "error",
            session: null,
            error: failureText("第二阶段任务状态读取", error),
          });
          return next;
        });
        return null;
      }
    },
    [normalizedOwnerId, runtime, stage2SessionsByTaskId],
  );

  const refreshResources = useCallback(
    () => requestResources(null, false),
    [requestResources],
  );
  const refreshTasks = useCallback(
    () => requestTasks(null, false),
    [requestTasks],
  );
  const refreshAll = useCallback(async () => {
    await Promise.all([refreshResources(), refreshTasks()]);
    if (selectedResourceId !== null) {
      await loadDetail(selectedResourceId, true);
    }
  }, [loadDetail, refreshResources, refreshTasks, selectedResourceId]);

  const runStage2TaskAction = useCallback(
    async (
      task: ResourceTaskProjection,
      action: ResourceControlPlaneStage2ActionKind,
    ) => {
      if (stage2ActionsByTaskId.get(task.task_id)?.busy === true) return;
      setStage2ActionsByTaskId((current) => {
        const next = new Map(current);
        next.set(task.task_id, { busy: true, error: null });
        return next;
      });
      let actionError: string | null = null;
      try {
        await executeResourceStage2TaskAction({
          task,
          action,
          runtime,
          reloadDetail: (resourceId) => loadDetail(resourceId, true),
        });
      } catch (error) {
        actionError =
          error instanceof Error && !(error instanceof DesktopRuntimeError)
            ? error.message
            : failureText("第二阶段任务操作", error);
      }
      setStage2SessionsByTaskId((current) => {
        const next = new Map(current);
        next.delete(task.task_id);
        return next;
      });
      await Promise.all([refreshResources(), refreshTasks()]);
      await loadDetail(task.resource_id, true);
      setStage2ActionsByTaskId((current) => {
        const next = new Map(current);
        next.set(task.task_id, { busy: false, error: actionError });
        return next;
      });
    },
    [
      loadDetail,
      refreshResources,
      refreshTasks,
      runtime,
      stage2ActionsByTaskId,
    ],
  );

  const priorOwnerIdRef = useRef(normalizedOwnerId);
  useEffect(() => {
    if (priorOwnerIdRef.current === normalizedOwnerId) return;
    priorOwnerIdRef.current = normalizedOwnerId;
    resourceRequestSequenceRef.current += 1;
    taskRequestSequenceRef.current += 1;
    setResources([]);
    setResourceNextCursor(null);
    setResourceError(null);
    setTasks([]);
    setTaskNextCursor(null);
    setTaskError(null);
    setDetailsByResourceId(new Map());
    setSelectedResourceId(null);
    setDetailState("idle");
    setDetailError(null);
    stage2SessionRequestSequencesRef.current.clear();
    setStage2SessionsByTaskId(new Map());
    setStage2ActionsByTaskId(new Map());
  }, [normalizedOwnerId]);

  useEffect(() => {
    if (normalizedOwnerId === null) {
      resourceRequestSequenceRef.current += 1;
      setResources([]);
      setResourceNextCursor(null);
      setResourceError(null);
      setDetailsByResourceId(new Map());
      setSelectedResourceId(null);
      setDetailError(null);
      setDetailState("idle");
      setResourceState("idle");
      return;
    }
    void requestResources(null, false);
  }, [normalizedOwnerId, requestResources]);

  useEffect(() => {
    if (normalizedOwnerId === null) {
      taskRequestSequenceRef.current += 1;
      setTasks([]);
      setTaskNextCursor(null);
      setTaskError(null);
      setTaskState("idle");
      return;
    }
    void requestTasks(null, false);
  }, [normalizedOwnerId, requestTasks]);

  useEffect(() => {
    if (selectedResourceId !== null) void loadDetail(selectedResourceId);
  }, [loadDetail, selectedResourceId]);

  const summaryByResourceId = useMemo(
    () => new Map(resources.map((entry) => [entry.resource_id, entry])),
    [resources],
  );
  const selectedDetail =
    selectedResourceId === null
      ? null
      : (detailsByResourceId.get(selectedResourceId) ?? null);

  useEffect(() => {
    const candidates = new Map<string, ResourceTaskProjection>();
    for (const task of tasks) candidates.set(task.task_id, task);
    for (const task of selectedDetail?.tasks ?? []) {
      candidates.set(task.task_id, task);
    }
    for (const task of candidates.values()) {
      if (
        task.stage === "stage2" &&
        (task.state === "waiting" || task.state === "failed")
      ) {
        void loadStage2TaskSession(task);
      }
    }
  }, [loadStage2TaskSession, selectedDetail, tasks]);

  return {
    ownerId: normalizedOwnerId,
    resourceFilter,
    taskFilter,
    resources,
    resourceState,
    resourceError,
    resourceNextCursor,
    tasks,
    taskState,
    taskError,
    taskNextCursor,
    selectedResourceId,
    selectedDetail,
    detailState,
    detailError,
    detailsByResourceId,
    summaryByResourceId,
    stage2SessionsByTaskId,
    stage2ActionsByTaskId,
    setResourceFilter,
    setTaskFilter,
    selectResource: (resourceId) => {
      setSelectedResourceId(resourceId);
      setDetailState(resourceId === null ? "idle" : "loading");
      setDetailError(null);
    },
    loadDetail,
    refreshResources,
    refreshTasks,
    refreshAll,
    loadMoreResources: () =>
      resourceNextCursor === null
        ? Promise.resolve()
        : requestResources(resourceNextCursor, true),
    loadMoreTasks: () =>
      taskNextCursor === null
        ? Promise.resolve()
        : requestTasks(taskNextCursor, true),
    loadStage2TaskSession,
    runStage2TaskAction,
  };
}
