import type { YichenDiagnosticCode } from "../../../../.tmp/yichen-contracts/index.js";
import type {
  ComponentAuthorRuntimeDiagnosticInput,
  ComponentAuthorRuntimeDiagnostics,
} from "../../../yichen-desktop-ui/src/components/component-author-runtime-core.js";
import { publishNotification } from "../../../yichen-desktop-ui/src/notifications/notification-center.js";

export type { YichenDiagnosticCode };
export type YichenDiagnosticInput = ComponentAuthorRuntimeDiagnosticInput;

type DiagnosticPolicy = Readonly<{
  suffix: string;
  message: string;
  level: "warning" | "error";
  causeSuffixes: ReadonlyArray<string>;
}>;

// Native persists one fixed author event. Only these original SDK causes may
// be translated into the captured component namespace; host codes are not sent.
const policies = new Map<YichenDiagnosticCode, DiagnosticPolicy>([
  [
    "component.author_operation_failed",
    {
      suffix: "author_operation_failed",
      message: "组件操作未能完成；请检查当前状态后重试。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.status_read_failed",
    {
      suffix: "status_read_failed",
      message: "组件状态读取失败，请稍后重试。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.status_publish_failed",
    {
      suffix: "status_publish_failed",
      message: "组件状态保存失败，请重试当前操作。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.content_read_failed",
    {
      suffix: "content_read_failed",
      message: "组件内容读取失败，请稍后重试。",
      level: "error",
      causeSuffixes: ["content_patch_subscription_failed"],
    },
  ],
  [
    "component.content_publish_failed",
    {
      suffix: "content_publish_failed",
      message: "组件内容保存失败，请重试当前操作。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.command_pull_failed",
    {
      suffix: "command_pull_failed",
      message: "组件命令读取失败，请稍后重试。",
      level: "error",
      causeSuffixes: ["command_hint_subscription_failed"],
    },
  ],
  [
    "component.command_ack_failed",
    {
      suffix: "command_ack_failed",
      message: "组件命令确认失败，系统将保留该命令并重试。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.handoff_failed",
    {
      suffix: "handoff_failed",
      message: "组件状态同步失败，当前切换已停止；请重试。",
      level: "error",
      causeSuffixes: ["handoff_registration_failed"],
    },
  ],
  [
    "component.handoff_timeout",
    {
      suffix: "handoff_timeout",
      message: "组件状态同步超时，当前切换已停止；请重试。",
      level: "error",
      causeSuffixes: [],
    },
  ],
  [
    "component.resource_capacity_exceeded",
    {
      suffix: "resource_capacity_exceeded",
      message: "组件资源已达到安全上限；请关闭不再使用的组件视窗后重试。",
      level: "warning",
      causeSuffixes: [
        "resource_holder_capacity_reached",
        "resource_global_capacity_reached",
        "resource_instance_capacity_reached",
      ],
    },
  ],
  [
    "component.resource_dispose_failed",
    {
      suffix: "resource_dispose_failed",
      message: "组件资源释放异常；请关闭相关视窗后重启易辰。",
      level: "error",
      causeSuffixes: [
        "resource_dispose_rejected",
        "resource_dispose_threw",
        "resource_dispose_timeout",
      ],
    },
  ],
]);

type Binding = Readonly<{
  componentId: string;
  instanceId: string;
  reportDiagnostic: (causeCode: string) => Promise<void>;
}>;

let binding: Binding | undefined;
const notificationTimes = new Map<string, number>();
const NOTIFICATION_COOLDOWN_MS = 30_000;
const WRITE_FAILURE_NOTIFICATION_COOLDOWN_MS = 5 * 60_000;
const MAX_DEDUPLICATION_KEYS = 128;

const diagnostics: ComponentAuthorRuntimeDiagnostics = Object.freeze({
  diagnosticTraceId,
  notifyYichenDiagnostic,
  recordYichenDiagnostic,
  recordYichenDiagnosticWithoutNotification,
});

/** The native callback has already captured authority; this binds only realm routing. */
export function bindComponentAuthorDiagnostics(
  scope: Readonly<{ componentId: string; instanceId: string }>,
  reportDiagnostic: (causeCode: string) => Promise<void>,
): ComponentAuthorRuntimeDiagnostics {
  if (binding !== undefined)
    throw new Error("component.author_diagnostics_already_bound");
  if (scope === null || typeof scope !== "object") {
    throw new Error("component.author_diagnostics_binding_invalid");
  }
  const { componentId, instanceId } = scope;
  if (
    !validCause(componentId) ||
    typeof instanceId !== "string" ||
    instanceId.length < 3 ||
    instanceId.length > 128 ||
    !/^[a-z0-9][a-z0-9._-]*$/u.test(instanceId) ||
    typeof reportDiagnostic !== "function"
  ) {
    throw new Error("component.author_diagnostics_binding_invalid");
  }
  if (binding !== undefined)
    throw new Error("component.author_diagnostics_already_bound");
  binding = Object.freeze({ componentId, instanceId, reportDiagnostic });
  return diagnostics;
}

type PreparedDiagnostic = Readonly<{
  binding: Binding;
  policy: DiagnosticPolicy;
  code: YichenDiagnosticCode;
  causeCode: string;
  traceId: string | undefined;
}>;

function prepare(input: YichenDiagnosticInput): PreparedDiagnostic {
  if (binding === undefined)
    throw new Error("component.author_diagnostics_unbound");
  if (input === null || typeof input !== "object") {
    throw new Error("component.author_diagnostic_scope_invalid");
  }
  const {
    componentId,
    instanceId,
    code,
    causeCode: requestedCause,
    traceId: requestedTrace,
  } = input;
  if (
    componentId !== binding.componentId ||
    instanceId !== binding.instanceId
  ) {
    throw new Error("component.author_diagnostic_scope_invalid");
  }
  const policy = policies.get(code);
  if (policy === undefined)
    throw new Error("component.author_diagnostic_code_unsupported");
  let suffix = policy.suffix;
  let causeCode: string;
  if (requestedCause === undefined) {
    causeCode = `${binding.componentId}.${suffix}`;
  } else if (
    code === "component.author_operation_failed" &&
    validCause(requestedCause) &&
    requestedCause.startsWith(`${binding.componentId}.`)
  ) {
    causeCode = requestedCause;
  } else {
    const cause = policy.causeSuffixes.find(
      (suffix) => requestedCause === `component.${suffix}`,
    );
    if (cause === undefined)
      throw new Error("component.author_diagnostic_cause_invalid");
    suffix = cause;
    causeCode = `${binding.componentId}.${suffix}`;
  }
  if (!validCause(causeCode))
    throw new Error("component.author_diagnostic_cause_invalid");
  const traceId = normalizedTraceId(requestedTrace);
  if (requestedTrace !== undefined && traceId === undefined) {
    throw new Error("component.author_diagnostic_trace_invalid");
  }
  return { binding, policy, code, causeCode, traceId };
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

export function notifyYichenDiagnostic(input: YichenDiagnosticInput): void {
  notify(prepare(input));
}

export async function recordYichenDiagnostic(
  input: YichenDiagnosticInput,
): Promise<void> {
  return write(input, true);
}

export async function recordYichenDiagnosticWithoutNotification(
  input: YichenDiagnosticInput,
): Promise<void> {
  return write(input, false);
}

async function write(
  input: YichenDiagnosticInput,
  shouldNotify: boolean,
): Promise<void> {
  const prepared = prepare(input);
  try {
    await prepared.binding.reportDiagnostic(prepared.causeCode);
    if (shouldNotify) notify(prepared);
  } catch (error) {
    if (isAuthenticationRequired(error)) return;
    if (
      shouldNotify &&
      claimNotification(
        "yichen.diagnostics_write_failed",
        WRITE_FAILURE_NOTIFICATION_COOLDOWN_MS,
      )
    ) {
      publishNotification({
        source: "易辰诊断",
        message: "组件诊断暂时无法保存；请重试操作，持续发生时重启易辰。",
        level: "warning",
        durationMs: 4_000,
      });
    }
  }
}

function notify(input: PreparedDiagnostic): void {
  const key = `${input.code}:${input.traceId ?? input.binding.componentId}`;
  if (!claimNotification(key, NOTIFICATION_COOLDOWN_MS)) return;
  publishNotification({
    source: "组件系统",
    message: input.policy.message,
    level: input.policy.level,
    durationMs: 4_000,
  });
}

function claimNotification(key: string, cooldown: number): boolean {
  const now = Date.now();
  const previous = notificationTimes.get(key);
  if (previous !== undefined && now - previous < cooldown) return false;
  notificationTimes.delete(key);
  notificationTimes.set(key, now);
  while (notificationTimes.size > MAX_DEDUPLICATION_KEYS) {
    const oldest = notificationTimes.keys().next().value;
    if (oldest === undefined) break;
    notificationTimes.delete(oldest);
  }
  return true;
}

function isAuthenticationRequired(error: unknown): boolean {
  if (error === "identity.authentication_required") return true;
  if (error === null || typeof error !== "object") return false;
  try {
    return Reflect.get(error, "code") === "identity.authentication_required";
  } catch {
    return false;
  }
}

function validCause(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length >= 3 &&
    value.length <= 128 &&
    /^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(value)
  );
}

function normalizedTraceId(value: string | undefined): string | undefined {
  return typeof value === "string" && /^[a-f0-9]{32}$/iu.test(value)
    ? value.toLowerCase()
    : undefined;
}
