import { invoke, isTauri } from "@tauri-apps/api/core";
import type {
  AiAvatarQuality,
  AiAvatarRenderBackend,
} from "../modules/ai-avatar/contracts.js";

export const VRM3D_FIXED_ACTIONS = Object.freeze([
  "vrm3d.idle",
  "vrm3d.wave",
  "vrm3d.nod",
  "vrm3d.think",
  "vrm3d.reply",
] as const);

export type Vrm3dFixedAction = (typeof VRM3D_FIXED_ACTIONS)[number];

export type Vrm3dStartRequest = Readonly<{
  sessionOwner: string;
  modelId: string;
  backend: AiAvatarRenderBackend;
  quality: AiAvatarQuality;
  scale: number;
  idleMotion: boolean;
  fixedMouthAnimation: boolean;
  alwaysOnTop: boolean;
  springBones: false;
  pointerTracking: false;
}>;

export type Vrm3dStartResult = Readonly<{
  sessionOwner: string;
  modelId: string;
  processId: number;
  backend: AiAvatarRenderBackend;
  adapterName: string;
  adapterType: string;
  adapterBackend: string;
  firstFrameWidth: number;
  firstFrameHeight: number;
  firstFrameNontransparentPixels: number;
  controlProfile: "vrm3d.standard";
  fixedMouthExpression: "aa" | "a";
  supportedExtensions: readonly string[];
  ignoredExtensions: readonly string[];
}>;

export type Vrm3dStopResult = Readonly<{
  stopped: boolean;
  forced: boolean;
  exitCode: number | null;
}>;

export type Vrm3dRuntimeStatus = Readonly<{
  active: boolean;
  ready: boolean;
  sessionOwner: string | null;
  modelId: string | null;
  backend: AiAvatarRenderBackend | null;
  processId: number | null;
}>;

function nativeRequired(): void {
  if (!isTauri()) throw new Error("ai_avatar.vrm3d_native_required");
}

export function hasNativeVrm3dRuntime(): boolean {
  return isTauri();
}

export async function startVrm3dRuntime(
  request: Vrm3dStartRequest,
): Promise<Vrm3dStartResult> {
  nativeRequired();
  const result = await invoke<Vrm3dStartResult>("ai_avatar_vrm3d_start", {
    request,
  });
  if (
    result.sessionOwner !== request.sessionOwner ||
    result.modelId !== request.modelId ||
    result.backend !== request.backend ||
    result.processId <= 0 ||
    result.firstFrameWidth <= 0 ||
    result.firstFrameHeight <= 0 ||
    result.firstFrameNontransparentPixels <= 0 ||
    result.controlProfile !== "vrm3d.standard" ||
    !["aa", "a"].includes(result.fixedMouthExpression) ||
    !Array.isArray(result.supportedExtensions) ||
    !Array.isArray(result.ignoredExtensions)
  ) {
    throw new Error("ai_avatar.vrm3d_invalid_ready_result");
  }
  return result;
}

export async function stopVrm3dRuntime(
  sessionOwner: string,
): Promise<Vrm3dStopResult> {
  nativeRequired();
  return invoke<Vrm3dStopResult>("ai_avatar_vrm3d_stop", { sessionOwner });
}

export async function forceStopVrm3dRuntime(
  sessionOwner: string,
): Promise<Vrm3dStopResult> {
  nativeRequired();
  return invoke<Vrm3dStopResult>("ai_avatar_vrm3d_force_stop", {
    sessionOwner,
  });
}

export async function publishVrm3dAction(
  sessionOwner: string,
  action: Vrm3dFixedAction,
): Promise<void> {
  nativeRequired();
  if (!VRM3D_FIXED_ACTIONS.includes(action)) {
    throw new Error("ai_avatar.vrm3d_action_not_allowed");
  }
  await invoke("ai_avatar_vrm3d_action", { sessionOwner, action });
}

export async function setVrm3dMouth(
  sessionOwner: string,
  open: boolean,
): Promise<void> {
  nativeRequired();
  await invoke("ai_avatar_vrm3d_mouth", { sessionOwner, open });
}

export async function queryVrm3dRuntimeStatus(): Promise<Vrm3dRuntimeStatus> {
  nativeRequired();
  return invoke<Vrm3dRuntimeStatus>("ai_avatar_vrm3d_status");
}
