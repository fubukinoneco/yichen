import type {
  PostgresRuntimeStatusSummary,
  RuntimeServiceState,
} from "../../../../.tmp/yichen-contracts/index.js";

export type RuntimeStatusTone = "neutral" | "positive" | "warning" | "negative";

export type RuntimeStatusPresentation = Readonly<{
  label: string;
  detail: string;
  tone: RuntimeStatusTone;
  canRetry: boolean;
}>;

const PRESENTATIONS: Readonly<
  Record<RuntimeServiceState, Omit<RuntimeStatusPresentation, "canRetry">>
> = {
  stopped: { label: "已停止", detail: "本地数据服务未运行", tone: "neutral" },
  starting: {
    label: "正在启动",
    detail: "正在准备本地数据服务",
    tone: "neutral",
  },
  healthy: { label: "运行正常", detail: "本地数据服务可用", tone: "positive" },
  degraded: {
    label: "服务异常",
    detail: "本地数据服务响应异常",
    tone: "warning",
  },
  stopping: {
    label: "正在停止",
    detail: "正在安全关闭本地数据服务",
    tone: "neutral",
  },
  restart_scheduled: {
    label: "等待重启",
    detail: "本地数据服务将自动重试",
    tone: "warning",
  },
  restart_exhausted: {
    label: "重试已停止",
    detail: "自动重试次数已用完",
    tone: "negative",
  },
  blocked: {
    label: "需要处理",
    detail: "本地数据服务无法自动恢复",
    tone: "negative",
  },
};

export function presentPostgresRuntimeStatus(
  status: PostgresRuntimeStatusSummary,
): RuntimeStatusPresentation {
  const presentation = PRESENTATIONS[status.state];
  return {
    ...presentation,
    canRetry: status.suggested_action === "retry",
  };
}
