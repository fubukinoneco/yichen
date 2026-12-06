export const AI_AVATAR_SETTINGS_SCHEMA_VERSION = 1 as const;

export type AiAvatarMode = "live2d" | "vrm3d" | "desktopPet";
export type AiAvatarEffectiveMode = "off" | "live2d" | "vrm3d" | "desktop_pet";
export type AiAvatarRenderBackend = "cpu" | "gpu";
export type AiAvatarQuality = "low" | "balanced" | "high";
export type AiAvatarBubbleFontStyle =
  | "system"
  | "rounded"
  | "serif"
  | "monospace";

export type AiAvatarBubbleGeometry = Readonly<{
  /** Physical desktop coordinates; negative values support left-side monitors. */
  x: number;
  y: number;
  width: number;
  height: number;
}>;

export type AiAvatarBubbleSettings = Readonly<{
  replyGeometry: AiAvatarBubbleGeometry | null;
  statusGeometry: AiAvatarBubbleGeometry | null;
  fontSize: number;
  fontStyle: AiAvatarBubbleFontStyle;
  opacity: number;
  borderColor: string;
  backgroundColor: string;
  durationMs: number;
}>;

export type AiAvatarLive2dSettings = Readonly<{
  modelId: string;
  /** The only production Live2D renderer is the bundled Pixi/WebGL path. */
  useGpu: true;
  quality: AiAvatarQuality;
  scale: number;
  idleMotion: boolean;
  pointerTracking: boolean;
  replyMotion: boolean;
  fixedMouthAnimation: boolean;
}>;

export type AiAvatarVrm3dSettings = Readonly<{
  modelId: string;
  useGpu: boolean;
  quality: AiAvatarQuality;
  scale: number;
  idleMotion: boolean;
  pointerTracking: boolean;
  springBones: boolean;
  fixedMouthAnimation: boolean;
}>;

export type AiAvatarDesktopPetSettings = Readonly<{
  modelId: string | null;
  /** The current Canvas2D pet runtime has no separate GPU backend. */
  useGpu: false;
  scale: number;
  roamDesktop: boolean;
  climbWindows: boolean;
  mouseGrab: boolean;
  throwOnRelease: boolean;
  randomActions: boolean;
  fixedMouthAnimation: boolean;
}>;

export type AiAvatarModeSettings = Readonly<{
  live2d: AiAvatarLive2dSettings;
  vrm3d: AiAvatarVrm3dSettings;
  desktopPet: AiAvatarDesktopPetSettings;
}>;

export type AiAvatarSettings = Readonly<{
  schemaVersion: typeof AI_AVATAR_SETTINGS_SCHEMA_VERSION;
  enabled: boolean;
  selectedMode: AiAvatarMode;
  alwaysOnTop: boolean;
  bubbles: AiAvatarBubbleSettings;
  modeSettings: AiAvatarModeSettings;
}>;

export type AiAvatarModeCapability = Readonly<{
  mode: AiAvatarMode;
  supportsCpu: boolean;
  supportsGpu: boolean;
}>;

export type AiAvatarBackendResolution = Readonly<{
  requestedBackend: AiAvatarRenderBackend;
  effectiveBackend: AiAvatarRenderBackend;
  supportsHardwareGpu: boolean;
  fallbackReason: "mode_gpu_unsupported" | null;
}>;

export type AiAvatarRuntimeSelection = Readonly<{
  effectiveMode: AiAvatarEffectiveMode;
  backend: AiAvatarBackendResolution | null;
}>;

export type AiAvatarRuntimeAvailability = Readonly<{
  ready: boolean;
  reason:
    | "mode_cpu_unsupported"
    | "mode_gpu_unsupported"
    | "live2d_renderer_pending"
    | "vrm3d_renderer_pending"
    | "desktop_pet_renderer_pending"
    | null;
}>;

export type AiAvatarCommitPayload = Readonly<{
  schemaVersion: typeof AI_AVATAR_SETTINGS_SCHEMA_VERSION;
  personId: string;
  settings: AiAvatarSettings;
  runtime: AiAvatarRuntimeSelection;
}>;
