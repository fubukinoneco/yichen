import type {
  YichenDiagnosticAppendRequest,
  YichenDiagnosticCode,
  YichenDiagnosticRecentRequest,
  YichenDiagnosticRecentResult,
  YichenDiagnosticRecord,
} from "../../../../.tmp/yichen-contracts/index.js";

import { publishNotification } from "../notifications/notification-center.js";
import {
  DesktopRuntimeError,
  invokeDesktopCommand,
} from "../platform/ipc-client.js";

export type { YichenDiagnosticCode, YichenDiagnosticRecord };

export const YICHEN_DIAGNOSTIC_CONTRACT_VERSION = 1 as const;

export type YichenDiagnosticInput = Readonly<{
  code: YichenDiagnosticCode;
  componentId?: string;
  instanceId?: string;
  causeCode?: string;
  traceId?: string;
}>;

type DiagnosticWriter = (
  request: YichenDiagnosticAppendRequest,
) => Promise<YichenDiagnosticRecord>;

const NOTIFICATION_COOLDOWN_MS = 30_000;
const WRITE_FAILURE_NOTIFICATION_COOLDOWN_MS = 5 * 60_000;
const MAX_DEDUPLICATION_KEYS = 128;
const notificationTimes = new Map<string, number>();
let correlationSequence = 0;

let diagnosticWriter: DiagnosticWriter = invokeDiagnosticAppend;
let currentTime = () => Date.now();

/**
 * Records only a stable code and an optional validated component id. Raw
 * exceptions, content, paths, URLs, tokens and free-form metadata are not part
 * of this boundary and therefore cannot reach the durable store.
 */
export async function recordYichenDiagnostic(
  input: YichenDiagnosticInput,
): Promise<void> {
  return writeYichenDiagnostic(input, true);
}

/** Host-only writer for authors that already own the user notification. */
export async function recordYichenDiagnosticWithoutNotification(
  input: YichenDiagnosticInput,
): Promise<void> {
  return writeYichenDiagnostic(input, false);
}

async function writeYichenDiagnostic(
  input: YichenDiagnosticInput,
  notify: boolean,
): Promise<void> {
  const componentId = normalizedComponentId(input.componentId);
  const instanceId = normalizedInstanceId(input.instanceId);
  const causeCode = normalizedCauseCode(input.causeCode);
  const traceId = normalizedTraceId(input.traceId);
  const request: YichenDiagnosticAppendRequest = {
    contract_version: YICHEN_DIAGNOSTIC_CONTRACT_VERSION,
    code: input.code,
    correlation_id: createCorrelationId(),
    component_id: componentId ?? null,
    instance_id: instanceId ?? null,
    cause_code: causeCode ?? null,
    trace_id: traceId ?? null,
  };
  try {
    await diagnosticWriter(request);
    if (notify) publishDiagnosticNotification(input.code, componentId, traceId);
  } catch (error) {
    // The durable ledger is intentionally identity-gated. An operation that
    // finishes after logout is stale work, not a broken diagnostics store.
    if (isAuthenticationRequiredDiagnosticError(error)) {
      return;
    }
    if (notify) publishWriteFailureNotification();
  }
}

function isAuthenticationRequiredDiagnosticError(error: unknown): boolean {
  // Command-envelope failures use DesktopRuntimeError. Tauri command guards
  // reject before an envelope exists and therefore surface the stable code as
  // a plain string.
  return (
    error === "identity.authentication_required" ||
    (error instanceof DesktopRuntimeError &&
      error.code === "identity.authentication_required")
  );
}

export function notifyYichenDiagnostic(input: YichenDiagnosticInput): void {
  const traceId = normalizedTraceId(input.traceId);
  publishDiagnosticNotification(
    input.code,
    normalizedComponentId(input.componentId),
    traceId,
  );
}

export async function readRecentYichenDiagnostics(
  limit = 100,
): Promise<ReadonlyArray<YichenDiagnosticRecord>> {
  const boundedLimit = Number.isFinite(limit)
    ? Math.min(512, Math.max(1, Math.round(limit)))
    : 100;
  const result = await invokeDesktopCommand<
    YichenDiagnosticRecentRequest,
    YichenDiagnosticRecentResult
  >("yichen_diagnostics_recent", "yichen.diagnostics_recent", {
    contract_version: YICHEN_DIAGNOSTIC_CONTRACT_VERSION,
    limit: boundedLimit,
  });
  return result.records;
}

function invokeDiagnosticAppend(
  request: YichenDiagnosticAppendRequest,
): Promise<YichenDiagnosticRecord> {
  return invokeDesktopCommand(
    "yichen_diagnostics_append",
    "yichen.diagnostics_append",
    request,
  );
}

function publishDiagnosticNotification(
  code: YichenDiagnosticCode,
  componentId: string | undefined,
  traceId: string | undefined,
): void {
  if (severityFor(code) === "info") return;
  const key =
    traceId === undefined
      ? `${code}:${componentId ?? "component"}`
      : `${code}:${traceId}`;
  if (!claimNotificationKey(key, NOTIFICATION_COOLDOWN_MS)) return;
  publishNotification({
    source: "组件系统",
    message: notificationMessage(code),
    level: severityFor(code),
    durationMs: 4_000,
  });
}

function publishWriteFailureNotification(): void {
  if (
    !claimNotificationKey(
      "yichen.diagnostics_write_failed",
      WRITE_FAILURE_NOTIFICATION_COOLDOWN_MS,
    )
  ) {
    return;
  }
  publishNotification({
    source: "易辰诊断",
    message: "组件诊断暂时无法保存；请重试操作，持续发生时重启易辰。",
    level: "warning",
    durationMs: 4_000,
  });
}

function claimNotificationKey(key: string, cooldownMs: number): boolean {
  const now = currentTime();
  const previous = notificationTimes.get(key);
  if (previous !== undefined && now - previous < cooldownMs) return false;
  notificationTimes.delete(key);
  notificationTimes.set(key, now);
  while (notificationTimes.size > MAX_DEDUPLICATION_KEYS) {
    const oldest = notificationTimes.keys().next().value;
    if (oldest === undefined) break;
    notificationTimes.delete(oldest);
  }
  return true;
}

function severityFor(code: YichenDiagnosticCode): "info" | "warning" | "error" {
  if (
    code === "component.discovery_completed" ||
    code === "component.initialization_completed" ||
    code === "component.instance_created" ||
    code === "component.instance_controlled" ||
    code === "component.projection_bound" ||
    code === "component.projection_released"
  ) {
    return "info";
  }
  return code === "component.metadata_record_rejected" ||
    code === "component.projection_restore_failed" ||
    code === "component.projection_restore_deferred" ||
    code === "component.resource_capacity_exceeded"
    ? "warning"
    : "error";
}

function notificationMessage(code: YichenDiagnosticCode): string {
  switch (code) {
    case "component.discovery_completed":
    case "component.initialization_completed":
    case "component.instance_created":
    case "component.instance_controlled":
    case "component.projection_bound":
    case "component.projection_released":
      return "组件运行检查点已完成。";
    case "component.discovery_failed":
      return "组件目录读取失败，请稍后重试。";
    case "component.initialization_failed":
      return "组件运行时初始化失败，请重启易辰后重试。";
    case "component.instance_create_failed":
      return "组件实例创建失败，请稍后重试。";
    case "component.instance_control_failed":
      return "组件状态切换失败，请稍后重试。";
    case "component.projection_bind_failed":
      return "组件视窗打开失败，请稍后重试。";
    case "component.projection_release_failed":
      return "组件视窗已关闭，但后台投影释放失败；系统将稍后清理。";
    case "component.metadata_read_failed":
      return "组件恢复记录无法读取；已保留当前可用桌面，请稍后重试。";
    case "component.metadata_record_rejected":
      return "一个无效组件恢复项已跳过；可重新打开该组件。";
    case "component.projection_restore_failed":
      return "一个组件视窗无法恢复，已从桌面布局中移除。";
    case "component.projection_restore_deferred":
      return "一个组件视窗暂未恢复；布局记录已保留，可稍后重试。";
    case "component.renderer_load_failed":
      return "组件视图加载失败，请关闭视窗后重新打开。";
    case "component.render_failed":
      return "组件视图运行异常，请关闭视窗后重新打开。";
    case "component.handoff_timeout":
      return "组件状态同步超时，当前切换已停止；请重试。";
    case "component.handoff_failed":
      return "组件状态同步失败，当前切换已停止；请重试。";
    case "component.resource_dispose_failed":
      return "组件资源释放异常；请关闭相关视窗后重启易辰。";
    case "component.identity_cleanup_failed":
      return "身份已退出，但组件会话清理失败；请重启易辰后再登录。";
    case "component.resource_capacity_exceeded":
      return "组件资源已达到安全上限；请关闭不再使用的组件视窗后重试。";
    case "component.author_operation_failed":
      return "组件操作未能完成；请检查当前状态后重试。";
    case "component.status_read_failed":
      return "组件状态读取失败，请稍后重试。";
    case "component.status_publish_failed":
      return "组件状态保存失败，请重试当前操作。";
    case "component.command_pull_failed":
      return "组件命令读取失败，请稍后重试。";
    case "component.command_ack_failed":
      return "组件命令确认失败，系统将保留该命令并重试。";
    case "component.content_read_failed":
      return "组件内容读取失败，请稍后重试。";
    case "component.content_publish_failed":
      return "组件内容保存失败，请重试当前操作。";
  }
}

function normalizedComponentId(value: string | undefined): string | undefined {
  if (
    value === undefined ||
    value.length < 3 ||
    value.length > 128 ||
    !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(value)
  ) {
    return undefined;
  }
  return value;
}

function normalizedInstanceId(value: string | undefined): string | undefined {
  if (
    value === undefined ||
    value.length < 3 ||
    value.length > 128 ||
    !/^[a-z0-9][a-z0-9._-]*$/u.test(value)
  ) {
    return undefined;
  }
  return value;
}

function normalizedCauseCode(value: string | undefined): string | undefined {
  if (
    value === undefined ||
    value.length < 3 ||
    value.length > 128 ||
    !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(value)
  ) {
    return undefined;
  }
  return value;
}

function normalizedTraceId(value: string | undefined): string | undefined {
  if (value === undefined || !/^[a-f0-9]{32}$/iu.test(value)) return undefined;
  return value.toLowerCase();
}

export function diagnosticTraceId(error: unknown): string | undefined {
  if (error === null || typeof error !== "object") return undefined;
  try {
    const traceId = Reflect.get(error, "traceId");
    return typeof traceId === "string" ? normalizedTraceId(traceId) : undefined;
  } catch {
    return undefined;
  }
}

function createCorrelationId(): string {
  try {
    const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join(
      "",
    );
  } catch {
    correlationSequence = (correlationSequence + 1) % Number.MAX_SAFE_INTEGER;
    const timestamp = Math.max(0, Math.round(currentTime()))
      .toString(16)
      .slice(-16)
      .padStart(16, "0");
    return `${timestamp}${correlationSequence.toString(16).padStart(16, "0")}`;
  }
}

export function installYichenDiagnosticsTestBridge(
  writer: DiagnosticWriter,
  now: () => number = () => Date.now(),
): () => void {
  const previousWriter = diagnosticWriter;
  const previousTime = currentTime;
  diagnosticWriter = writer;
  currentTime = now;
  correlationSequence = 0;
  notificationTimes.clear();
  return () => {
    diagnosticWriter = previousWriter;
    currentTime = previousTime;
    correlationSequence = 0;
    notificationTimes.clear();
  };
}
