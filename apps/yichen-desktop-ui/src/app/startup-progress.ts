export type StartupStageStatus =
  | "pending"
  | "loading"
  | "ready"
  | "configuration_only"
  | "repair"
  | "failed"
  | "unavailable"
  | "unknown"
  | "not_applicable";

export type StartupReadStatus = "loading" | "ready" | "failed";

export const foregroundStartupStages = [
  ["desktop_core", "桌面核心"],
  ["identity", "身份状态"],
  ["runtime_events", "桌面事件"],
  ["mode", "运行模式"],
  ["visual_preferences", "视觉设置"],
  ["workspace_snapshot", "工作区列表"],
  ["workspace_page", "当前工作区"],
  ["layout", "工作区布局"],
  ["desktop_shell", "桌面界面"],
] as const;

export type ForegroundStage = (typeof foregroundStartupStages)[number][0];
export type StartupReadStage = Exclude<ForegroundStage, "runtime_events" | "desktop_shell">;
export type StartupReadObserver = (stage: StartupReadStage, status: StartupReadStatus) => void;

export const backgroundStartupStages = [
  ["postgres", "本机工作区数据库"],
  ["server_listener", "工作区服务恢复"],
  ["workspace_services", "本机组件与服务准备"],
  ["beichen", "北辰中枢"],
  ["workbench", "对话工作台", "共享服务就绪后并行"],
  ["personal_listener", "个人设备服务恢复", "登录后独立启动"],
] as const;

export type BackgroundStage = (typeof backgroundStartupStages)[number][0];
export type BackgroundStartupSnapshot = Readonly<{
  generation: number;
  stages: Readonly<Record<BackgroundStage, StartupStageStatus>>;
}>;

export type StartupProgressRow = Readonly<{
  id: string;
  label: string;
  status: StartupStageStatus;
  orderNote?: string;
}>;

export function startupProgressRows<Stage extends string>(
  stages: ReadonlyArray<readonly [Stage, string, string?]>,
  status: (stage: Stage) => StartupStageStatus,
): StartupProgressRow[] {
  return stages.map(([id, label, orderNote]) => ({
    id,
    label,
    status: status(id),
    ...(orderNote === undefined ? {} : { orderNote }),
  }));
}

export function summarizeStartup(rows: ReadonlyArray<StartupProgressRow>) {
  let ready = 0;
  let waiting = 0;
  const applicable = rows.filter(({ status }) => status !== "not_applicable");
  for (const { status } of applicable) {
    if (status === "ready") ready += 1;
    if (status === "loading" || status === "pending") waiting += 1;
  }
  const planned = applicable.length;
  return {
    applicable,
    planned,
    ready,
    waiting,
    remaining: planned === 0 ? 0 : Math.ceil(100 * (planned - ready) / planned),
  };
}

export function parseBackgroundStartupSnapshot(value: unknown): BackgroundStartupSnapshot | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const snapshot = value as Record<string, unknown>;
  if (Object.keys(snapshot).length !== 2 || typeof snapshot.generation !== "number" ||
      !Number.isSafeInteger(snapshot.generation) || snapshot.generation < 1 ||
      snapshot.stages === null || typeof snapshot.stages !== "object" || Array.isArray(snapshot.stages)) return null;
  const stages = snapshot.stages as Record<string, unknown>;
  if (Object.keys(stages).length !== backgroundStartupStages.length) return null;
  for (const [stage] of backgroundStartupStages) {
    const status = stages[stage];
    if (stage === "workbench" && status === "configuration_only") continue;
    if (status !== "pending" && status !== "loading" && status !== "ready" && status !== "repair" &&
        status !== "failed" && status !== "unavailable" && status !== "unknown" &&
        status !== "not_applicable") return null;
  }
  return { generation: snapshot.generation, stages: stages as BackgroundStartupSnapshot["stages"] };
}

export type BackgroundStartupObservation = Readonly<{
  snapshot: BackgroundStartupSnapshot | null;
  tracking: boolean;
  delayed: boolean;
}>;

export const initialBackgroundStartupObservation: BackgroundStartupObservation = {
  snapshot: null, tracking: false, delayed: false,
};

export function observeBackgroundStartup(ports: {
  read: () => Promise<BackgroundStartupSnapshot | null>;
  subscribe: (changed: () => void) => Promise<() => void>;
  publish: (observation: BackgroundStartupObservation) => void;
  readWaitMs: number;
}) {
  let disposed = false;
  let dirty = false;
  let reading = false;
  let unlisten: (() => void) | undefined;
  let delay: ReturnType<typeof setTimeout> | undefined;
  let observation = initialBackgroundStartupObservation;
  let latestGeneration = 0;

  const publish = (patch: Partial<BackgroundStartupObservation>) => {
    if (disposed) return;
    observation = { ...observation, ...patch };
    ports.publish(observation);
  };
  async function consume() {
    reading = true;
    while (dirty && !disposed) {
      dirty = false;
      delay = setTimeout(() => publish({ delayed: true }), ports.readWaitMs);
      try {
        const snapshot = await ports.read();
        if (snapshot === null) {
          publish({ snapshot: null, delayed: true });
        } else if (snapshot.generation >= latestGeneration) {
          latestGeneration = snapshot.generation;
          publish({ snapshot, delayed: false });
        } else {
          publish({ delayed: true });
        }
      } catch {
        publish({ snapshot: null, delayed: true });
      } finally {
        clearTimeout(delay);
      }
    }
    reading = false;
  }
  function refresh() {
    if (disposed) return;
    dirty = true;
    if (!reading) void consume();
  }
  void ports.subscribe(refresh).then((stop) => {
    if (disposed) {
      stop();
      return;
    }
    unlisten = stop;
    publish({ tracking: true });
    // The initial read may have preceded a transition while subscribing.
    refresh();
  }, () => publish({ tracking: false }));
  refresh();
  return {
    refresh,
    dispose() {
      disposed = true;
      clearTimeout(delay);
      unlisten?.();
    },
  };
}

export function backgroundStartupProgress(observation: BackgroundStartupObservation) {
  return startupProgressRows(backgroundStartupStages, (stage) => {
    const status = observation.snapshot?.stages[stage];
    if (status === undefined) return "unknown";
    if ((observation.delayed || !observation.tracking) && (status === "loading" || status === "pending")) {
      return "unknown";
    }
    return status;
  }).map((row) => row.status === "configuration_only" ? {
    ...row, orderNote: "设置 → 对话工作台 → 默认模型设置 → 对话模型",
  } : row);
}

export async function observeStartupRead<T>(
  stage: StartupReadStage,
  read: () => T | Promise<T>,
  observe?: StartupReadObserver,
): Promise<T> {
  observe?.(stage, "loading");
  try {
    const value = await read();
    observe?.(stage, "ready");
    return value;
  } catch (error) {
    observe?.(stage, "failed");
    throw error;
  }
}
