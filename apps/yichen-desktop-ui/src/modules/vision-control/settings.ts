export type VisionControlMode = "vision_only" | "full_control";
export type VisionResolution = "720p" | "1080p" | "2k" | "4k";
export type VisionControlExitReason =
  | "target_unavailable"
  | "control_session_lost"
  | "runtime_scope_changed";

export type VisionControlSettings = Readonly<{
  enabled: boolean;
  modeName: VisionControlMode;
  captureObject: "display" | "window";
  captureDisplayId: string | null;
  captureDisplayTitle: string | null;
  captureWindowId: string | null;
  captureWindowTitle: string | null;
  conversationResolution: VisionResolution;
  showCaptureInConversation: boolean;
  sentinelResolution: VisionResolution;
  sentinelEnabled: boolean;
  sentinelIntervalSeconds: number;
  cacheMaxFiles: number;
  cacheCleanupCount: number;
  passivePrompt: string;
  activePrompt: string;
  lastExitReason: VisionControlExitReason | null;
}>;

const legacyDefaultActivePrompts = new Set([
  "【主动视觉轮询】本次请求由视觉模块定时触发，不是用户发言。请检查所附实时画面并自行判断是否需要处理；只有确有异常、风险或需要用户介入时才通过通知能力告知用户，否则无需生成面向用户的消息。若快照缺失请记录该事实，不要臆测画面。",
  "【主动视觉巡检】本次请求由视觉控制模块定时触发，不是用户发言。请检查所附实时画面并自行判断是否需要处理；只有确有异常、风险或需要用户介入时才通过通知能力告知用户，否则无需生成面向用户的消息。若快照缺失请记录该事实，不要臆测画面。",
  "【主动视觉巡检】本次请求由视觉模块定时触发，不是用户发言。请检查所附实时画面并自行判断是否需要处理；只有确有异常、风险或需要用户介入时才通过通知能力告知用户，否则无需生成面向用户的消息。若快照缺失请记录该事实，不要臆测画面。",
]);

const legacyDefaultPassivePrompt =
  "【视觉上下文】当前对话已自动附带你当前屏幕的视觉快照。请以当前视觉内容为准，结合用户文字回答问题；若快照缺失请明确指出。";

export const defaultVisionControlSettings: VisionControlSettings =
  Object.freeze({
    enabled: false,
    modeName: "vision_only",
    captureObject: "display",
    captureDisplayId: null,
    captureDisplayTitle: null,
    captureWindowId: null,
    captureWindowTitle: null,
    conversationResolution: "720p",
    showCaptureInConversation: false,
    sentinelResolution: "720p",
    sentinelEnabled: false,
    sentinelIntervalSeconds: 30,
    cacheMaxFiles: 10,
    cacheCleanupCount: 5,
    passivePrompt:
      "结合用户文字与所选目标的实际快照回答，不臆测未看到的画面。",
    activePrompt:
      "基于实际快照判断是否需要处理，仅在确有必要时通知用户；缺图时不臆测。",
    lastExitReason: null,
  });

export const visionControlStorageKey = "yichen.vision_control.settings.v1";
const visionControlRuntimeActivationKey =
  "yichen.vision_control.runtime_activation.v1";

export function loadVisionControlSettings(): VisionControlSettings {
  if (typeof localStorage === "undefined") return defaultVisionControlSettings;
  const raw = localStorage.getItem(visionControlStorageKey);
  if (!raw) return defaultVisionControlSettings;
  try {
    const value = JSON.parse(raw) as Partial<VisionControlSettings>;
    const merged = { ...defaultVisionControlSettings, ...value };
    const normalized = normalizeVisionControlSettings(merged);
    if (normalized.enabled && !runtimeActivationMatches(normalized)) {
      return {
        ...normalized,
        enabled: false,
        sentinelEnabled: false,
        lastExitReason: "runtime_scope_changed",
      };
    }
    return normalized;
  } catch {
    return defaultVisionControlSettings;
  }
}

export function normalizeVisionControlSettings(
  value: Partial<VisionControlSettings>,
): VisionControlSettings {
  const base = { ...defaultVisionControlSettings, ...value };
  const cacheMaxFiles = normalizeBoundedInteger(base.cacheMaxFiles, 1, 10, 10);
  const cacheCleanupCount = normalizeBoundedInteger(
    base.cacheCleanupCount,
    1,
    cacheMaxFiles,
    Math.min(defaultVisionControlSettings.cacheCleanupCount, cacheMaxFiles),
  );
  return {
    enabled: Boolean(base.enabled),
    modeName: base.modeName === "full_control" ? "full_control" : "vision_only",
    captureObject: base.captureObject === "window" ? "window" : "display",
    captureDisplayId: normalizeTargetId(base.captureDisplayId, "display:"),
    captureDisplayTitle: normalizeOptionalText(base.captureDisplayTitle, 512),
    captureWindowId: normalizeTargetId(base.captureWindowId, "window:"),
    captureWindowTitle: normalizeOptionalText(base.captureWindowTitle, 512),
    conversationResolution: normalizeResolution(
      base.conversationResolution,
      defaultVisionControlSettings.conversationResolution,
    ),
    showCaptureInConversation: base.showCaptureInConversation === true,
    sentinelResolution: normalizeResolution(
      base.sentinelResolution,
      defaultVisionControlSettings.sentinelResolution,
    ),
    sentinelEnabled: Boolean(base.sentinelEnabled),
    sentinelIntervalSeconds:
      typeof base.sentinelIntervalSeconds === "number" &&
      Number.isFinite(base.sentinelIntervalSeconds) &&
      base.sentinelIntervalSeconds >= 5
        ? Math.floor(base.sentinelIntervalSeconds)
        : defaultVisionControlSettings.sentinelIntervalSeconds,
    cacheMaxFiles,
    cacheCleanupCount,
    passivePrompt:
      typeof base.passivePrompt === "string" &&
      base.passivePrompt !== legacyDefaultPassivePrompt
        ? base.passivePrompt
        : defaultVisionControlSettings.passivePrompt,
    activePrompt: normalizeActivePrompt(base.activePrompt),
    lastExitReason:
      base.lastExitReason === "target_unavailable" ||
      base.lastExitReason === "control_session_lost" ||
      base.lastExitReason === "runtime_scope_changed"
        ? base.lastExitReason
        : null,
  };
}

function normalizeActivePrompt(value: unknown): string {
  if (typeof value !== "string" || legacyDefaultActivePrompts.has(value)) {
    return defaultVisionControlSettings.activePrompt;
  }
  return value;
}

function normalizeBoundedInteger(
  value: unknown,
  minimum: number,
  maximum: number,
  fallback: number,
): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.min(maximum, Math.max(minimum, Math.floor(value)))
    : fallback;
}

function normalizeTargetId(
  value: unknown,
  expectedPrefix: "display:" | "window:",
): string | null {
  return typeof value === "string" &&
    value.startsWith(expectedPrefix) &&
    value.length <= 256
    ? value
    : null;
}

function normalizeOptionalText(
  value: unknown,
  maxLength: number,
): string | null {
  if (typeof value !== "string") return null;
  const normalized = value.trim();
  return normalized.length > 0 && normalized.length <= maxLength
    ? normalized
    : null;
}

function normalizeResolution(
  value: VisionResolution | undefined,
  fallback: VisionResolution,
): VisionResolution {
  return value === "720p" ||
    value === "1080p" ||
    value === "2k" ||
    value === "4k"
    ? value
    : fallback;
}

export function saveVisionControlSettings(
  settings: VisionControlSettings,
): void {
  if (typeof localStorage === "undefined") return;
  const normalized = normalizeVisionControlSettings(settings);
  localStorage.setItem(visionControlStorageKey, JSON.stringify(normalized));
  writeRuntimeActivation(normalized);
}

export function disableVisionControlForUnavailableTarget(): boolean {
  return disableVisionControl("target_unavailable");
}

export function disableVisionControlForLostControlSession(): boolean {
  return disableVisionControl("control_session_lost");
}

export function disableVisionControlForRuntimeScopeChange(): boolean {
  return disableVisionControl("runtime_scope_changed");
}

function disableVisionControl(reason: VisionControlExitReason): boolean {
  const current = loadVisionControlSettings();
  if (!current.enabled) return false;
  saveVisionControlSettings({
    ...current,
    enabled: false,
    sentinelEnabled: false,
    lastExitReason: reason,
  });
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event("vision-control:changed"));
    const reasonEvent =
      reason === "target_unavailable"
        ? "vision-control:target-unavailable"
        : reason === "control_session_lost"
          ? "vision-control:control-session-lost"
          : "vision-control:runtime-scope-changed";
    window.dispatchEvent(new Event(reasonEvent));
  }
  return true;
}

function runtimeActivationMatches(settings: VisionControlSettings): boolean {
  if (typeof sessionStorage === "undefined") return false;
  try {
    const raw = sessionStorage.getItem(visionControlRuntimeActivationKey);
    if (!raw) return false;
    const value = JSON.parse(raw) as Record<string, unknown>;
    return (
      value.modeName === settings.modeName &&
      value.captureObject === settings.captureObject &&
      value.targetId === selectedRuntimeTargetId(settings)
    );
  } catch {
    return false;
  }
}

function writeRuntimeActivation(settings: VisionControlSettings): void {
  if (typeof sessionStorage === "undefined") return;
  if (!settings.enabled) {
    sessionStorage.removeItem(visionControlRuntimeActivationKey);
    return;
  }
  sessionStorage.setItem(
    visionControlRuntimeActivationKey,
    JSON.stringify({
      modeName: settings.modeName,
      captureObject: settings.captureObject,
      targetId: selectedRuntimeTargetId(settings),
    }),
  );
}

function selectedRuntimeTargetId(
  settings: VisionControlSettings,
): string | null {
  return settings.captureObject === "window"
    ? settings.captureWindowId
    : settings.captureDisplayId;
}
