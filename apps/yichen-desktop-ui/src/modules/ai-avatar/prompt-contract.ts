import type { ActivityContextEnvelope } from "../../../../../.tmp/yichen-contracts/index.js";
import { HIYORI_FIXED_ACTIONS } from "../live2d/action-catalog.js";
import type {
  AiAvatarEffectiveMode,
  AiAvatarRuntimeSelection,
  AiAvatarSettings,
} from "./contracts.js";
import { DESKTOP_PET_ACTION_CUES } from "./desktop-pet-pack.js";
import {
  resolveAiAvatarRuntimeAvailability,
  resolveAiAvatarRuntimeSelection,
} from "./mode-capabilities.js";
import { hasVerifiedVrm3dStandardProfile } from "./vrm3d-control-profile.js";

export const AI_AVATAR_ACTION_CHANNEL = "ai_avatar" as const;
export const AI_AVATAR_CONTROL_PROMPT_REFERENCE =
  "yichen.dynamic.ai_avatar.current_model_control" as const;

export type AiAvatarControlProfile =
  | "off"
  | "live2d.hiyori"
  | "live2d.none"
  | "vrm3d.standard"
  | "vrm3d.none"
  | "desktop_pet.codex_v2"
  | "desktop_pet.none";

const LIVE2D_HIYORI_ACTIONS = Object.freeze(
  HIYORI_FIXED_ACTIONS.map((entry) => entry.action),
);

const VRM3D_STANDARD_ACTIONS = Object.freeze([
  "vrm3d.idle",
  "vrm3d.wave",
  "vrm3d.nod",
  "vrm3d.think",
  "vrm3d.reply",
] as const);

const DESKTOP_PET_CODEX_V2_ACTIONS = Object.freeze(
  DESKTOP_PET_ACTION_CUES.map((cue) => `desktop_pet.${cue}`),
);

const NO_ACTIONS = Object.freeze([] as const);

export const AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE: Readonly<
  Record<AiAvatarControlProfile, readonly string[]>
> = Object.freeze({
  off: NO_ACTIONS,
  "live2d.hiyori": LIVE2D_HIYORI_ACTIONS,
  "live2d.none": NO_ACTIONS,
  "vrm3d.standard": VRM3D_STANDARD_ACTIONS,
  "vrm3d.none": NO_ACTIONS,
  "desktop_pet.codex_v2": DESKTOP_PET_CODEX_V2_ACTIONS,
  "desktop_pet.none": NO_ACTIONS,
});

/**
 * Compatibility projection for mode-level diagnostics. Command validation
 * always uses the more specific control profile above.
 */
export const AI_AVATAR_ALLOWED_ACTIONS: Readonly<
  Record<AiAvatarEffectiveMode, readonly string[]>
> = Object.freeze({
  off: NO_ACTIONS,
  live2d: LIVE2D_HIYORI_ACTIONS,
  vrm3d: VRM3D_STANDARD_ACTIONS,
  desktop_pet: DESKTOP_PET_CODEX_V2_ACTIONS,
});

const AI_AVATAR_ACTION_SETS_BY_PROFILE: Readonly<
  Record<AiAvatarControlProfile, ReadonlySet<string>>
> = {
  off: new Set(),
  "live2d.hiyori": new Set(LIVE2D_HIYORI_ACTIONS),
  "live2d.none": new Set(),
  "vrm3d.standard": new Set(VRM3D_STANDARD_ACTIONS),
  "vrm3d.none": new Set(),
  "desktop_pet.codex_v2": new Set(DESKTOP_PET_CODEX_V2_ACTIONS),
  "desktop_pet.none": new Set(),
};

export type AiAvatarActionCommand = Readonly<{
  channel: typeof AI_AVATAR_ACTION_CHANNEL;
  action: string;
}>;

export type AiAvatarActionExecutor = (
  command: AiAvatarActionCommand,
) => void | Promise<void>;

export type AiAvatarActionExecutors = Readonly<
  Partial<Record<Exclude<AiAvatarEffectiveMode, "off">, AiAvatarActionExecutor>>
>;

export type AiAvatarCommittedSettings = Pick<
  AiAvatarSettings,
  "enabled" | "selectedMode" | "modeSettings"
>;

export type AiAvatarCommittedSettingsReader = () => AiAvatarCommittedSettings;

type AiAvatarActiveControl = Readonly<{
  runtime: AiAvatarRuntimeSelection;
  controlProfile: AiAvatarControlProfile;
}>;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function topLevelJsonObjectKeys(source: string): readonly string[] | null {
  const trimmed = source.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
  const keys: string[] = [];
  let depth = 0;
  let index = 0;
  while (index < trimmed.length) {
    const character = trimmed[index];
    if (character === '"') {
      const start = index;
      index += 1;
      let escaped = false;
      while (index < trimmed.length) {
        const current = trimmed[index];
        index += 1;
        if (escaped) {
          escaped = false;
        } else if (current === "\\") {
          escaped = true;
        } else if (current === '"') {
          break;
        }
      }
      if (trimmed[index - 1] !== '"') return null;
      let following = index;
      while (/\s/u.test(trimmed[following] ?? "")) following += 1;
      if (depth === 1 && trimmed[following] === ":") {
        const decoded = JSON.parse(trimmed.slice(start, index)) as unknown;
        if (typeof decoded !== "string") return null;
        keys.push(decoded);
      }
      continue;
    }
    if (character === "{" || character === "[") {
      depth += 1;
    } else if (character === "}" || character === "]") {
      depth -= 1;
      if (depth < 0) return null;
    }
    index += 1;
  }
  return depth === 0 ? keys : null;
}

function parseRecord(value: unknown): Record<string, unknown> | null {
  try {
    if (typeof value === "string") {
      if (value.length === 0 || value.length > 512) return null;
      const parsed = JSON.parse(value) as unknown;
      if (!isRecord(parsed)) return null;
      const sourceKeys = topLevelJsonObjectKeys(value);
      if (
        sourceKeys === null ||
        sourceKeys.length !== 2 ||
        new Set(sourceKeys).size !== 2 ||
        !sourceKeys.includes("channel") ||
        !sourceKeys.includes("action")
      ) {
        return null;
      }
      return parsed;
    }
    return isRecord(value) ? value : null;
  } catch {
    return null;
  }
}

export function resolveAiAvatarControlProfile(
  settings: AiAvatarCommittedSettings,
): AiAvatarControlProfile {
  if (settings.enabled !== true) return "off";
  const selectedMode = settings.selectedMode;
  const modeSettings = settings.modeSettings;
  if (selectedMode === "live2d") {
    return modeSettings.live2d.modelId === "hiyori"
      ? "live2d.hiyori"
      : "live2d.none";
  }
  if (selectedMode === "vrm3d") {
    return hasVerifiedVrm3dStandardProfile(modeSettings.vrm3d.modelId)
      ? "vrm3d.standard"
      : "vrm3d.none";
  }
  return modeSettings.desktopPet.modelId === null
    ? "desktop_pet.none"
    : "desktop_pet.codex_v2";
}

function resolveAiAvatarActiveControl(
  settings: AiAvatarCommittedSettings,
): AiAvatarActiveControl {
  const runtime = resolveAiAvatarRuntimeSelection(settings);
  if (
    runtime.effectiveMode === "off" ||
    !resolveAiAvatarRuntimeAvailability(settings).ready
  ) {
    return {
      runtime: { effectiveMode: "off", backend: null },
      controlProfile: "off",
    };
  }
  const controlProfile = resolveAiAvatarControlProfile(settings);
  if (
    runtime.effectiveMode === "vrm3d" &&
    controlProfile !== "vrm3d.standard"
  ) {
    return {
      runtime: { effectiveMode: "off", backend: null },
      controlProfile: "off",
    };
  }
  return { runtime, controlProfile };
}

export function parseAiAvatarActionCommand(
  value: unknown,
  controlProfile: AiAvatarControlProfile,
): AiAvatarActionCommand | null {
  const parsed = parseRecord(value);
  if (parsed === null) return null;
  try {
    const keys = Object.keys(parsed);
    const channel = parsed.channel;
    const action = parsed.action;
    if (
      keys.length !== 2 ||
      !keys.includes("channel") ||
      !keys.includes("action") ||
      channel !== AI_AVATAR_ACTION_CHANNEL ||
      typeof action !== "string" ||
      !AI_AVATAR_ACTION_SETS_BY_PROFILE[controlProfile].has(action)
    ) {
      return null;
    }
    return {
      channel: AI_AVATAR_ACTION_CHANNEL,
      action,
    };
  } catch {
    return null;
  }
}

function renderAiAvatarControlInstructions(
  runtime: AiAvatarRuntimeSelection,
  controlProfile: AiAvatarControlProfile,
  status?: AiAvatarPromptStatus,
): string {
  const mode = runtime.effectiveMode;
  if (!(status?.enabled ?? mode !== "off")) {
    return [
      "[形象模块]",
      "目前关闭，支持 Live2D、桌宠和 3D。确有需要且已确认宿主性能允许时，可恢复已保存的形象。",
      "快捷指令：打开形象模块（yichen.ai_avatar.enable）。",
      "开关工具仅在人类已开启北辰核心管理员权限时可用；不得自行提权。关闭时不输出动作。",
    ].join("\n");
  }
  if (mode === "off") {
    return ["[形象模块]", `配置已开启，渲染未就绪（${status?.runtimePhase ?? "inactive"}）；不得输出动作。`,
      "关闭：yichen.ai_avatar.disable，仅在人类已开启北辰核心管理员权限时可用。"].join("\n");
  }
  const actions = AI_AVATAR_ALLOWED_ACTIONS_BY_PROFILE[controlProfile];
  const actionList = actions.length === 0 ? "[]" : JSON.stringify(actions);
  return [
    "[形象模块]",
    `mode=${mode}`,
    `control_profile=${controlProfile}`,
    `allowed_actions=${actionList}`,
    '按需每回复至多一条独占行动作：{"channel":"ai_avatar","action":"<allowed_actions 中的值>"}。不用代码块，不加其他参数；空列表禁止动作。',
    "关闭：yichen.ai_avatar.disable，仅在人类已开启北辰核心管理员权限时可用。",
  ].join("\n");
}

export type AiAvatarPromptStatus = Readonly<{ enabled: boolean; runtimePhase: string }>;

/** Stable reference placed in YiChen's fixed prompt. It contains no mode data. */
export function buildAiAvatarPromptReference(): string {
  return AI_AVATAR_CONTROL_PROMPT_REFERENCE;
}

/**
 * Adds only committed script-resolved identifiers to YiChen's trusted activity
 * projection. Beichen resolves the stable reference and action list itself.
 */
export function withAiAvatarControlContext(
  envelope: ActivityContextEnvelope,
  settings: AiAvatarCommittedSettings,
): ActivityContextEnvelope {
  const { runtime, controlProfile } = resolveAiAvatarActiveControl(settings);
  return {
    ...envelope,
    projection: {
      ...envelope.projection,
      fields: [
        ...envelope.projection.fields.filter(
          (field) =>
            field.key !== "ai_avatar.mode" &&
            field.key !== "ai_avatar.control_profile",
        ),
        {
          key: "ai_avatar.mode",
          value: { type: "string", value: runtime.effectiveMode },
          source: "system",
          committed_revision: null,
        },
        {
          key: "ai_avatar.control_profile",
          value: { type: "string", value: controlProfile },
          source: "system",
          committed_revision: null,
        },
      ],
    },
  };
}

/**
 * Script-only dynamic reference resolver. The current mode, model profile, and
 * allowlist are selected from committed settings without an LLM decision.
 */
export function resolveAiAvatarPromptReference(
  reference: string,
  settings: AiAvatarCommittedSettings,
  status?: AiAvatarPromptStatus,
): string | null {
  if (reference !== AI_AVATAR_CONTROL_PROMPT_REFERENCE) return null;
  const { runtime, controlProfile } = resolveAiAvatarActiveControl(settings);
  return renderAiAvatarControlInstructions(runtime, controlProfile, status);
}

/**
 * Script-only command gate and dispatcher. Unknown, cross-profile, or extended
 * commands never reach a renderer executor.
 */
export async function dispatchAiAvatarActionCommand(
  value: unknown,
  readCommittedSettings: AiAvatarCommittedSettingsReader,
  executors: AiAvatarActionExecutors,
): Promise<boolean> {
  let runtime: AiAvatarRuntimeSelection;
  let controlProfile: AiAvatarControlProfile;
  try {
    const settings = readCommittedSettings();
    ({ runtime, controlProfile } = resolveAiAvatarActiveControl(settings));
  } catch {
    return false;
  }
  const mode = runtime.effectiveMode;
  if (mode === "off") return false;
  const command = parseAiAvatarActionCommand(value, controlProfile);
  if (command === null) return false;
  const executor = executors[mode];
  if (executor === undefined) return false;
  await executor(command);
  return true;
}
