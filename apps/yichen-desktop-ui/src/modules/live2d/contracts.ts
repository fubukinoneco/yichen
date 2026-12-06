export type Live2dQuality = "low" | "balanced" | "high";
export type Live2dModelId = string;
export type Live2dExpression = "auto" | "neutral" | "happy" | "focused";
export type Live2dBubbleFontStyle =
  | "system"
  | "rounded"
  | "serif"
  | "monospace";
export type Live2dBubbleGeometry = Readonly<{
  /** Physical desktop coordinates; negative values support left-side monitors. */
  x: number;
  y: number;
  width: number;
  height: number;
}>;
export type Live2dBubbleLayout = Readonly<{
  reply: Live2dBubbleGeometry;
  status: Live2dBubbleGeometry;
}>;
export type Live2dWindowInputRect = Readonly<{
  x: number;
  y: number;
  width: number;
  height: number;
}>;
export type Live2dWindowInputRegion = Readonly<{
  surface_width: number;
  surface_height: number;
  visible_rects: ReadonlyArray<Live2dWindowInputRect>;
}>;
export type Live2dActivityPhase = "processing" | "thinking" | "tool";
export type Live2dActivityCue = Live2dActivityPhase | "reply";
export type Live2dMotionGroup = "Idle" | "TapBody";
export type Live2dActivityMotionGroup = "none" | Live2dMotionGroup;
export type Live2dCueExpression = Live2dExpression | "none";

export type Live2dActivityBinding = Readonly<{
  motionGroup: Live2dActivityMotionGroup;
  motionIndex: number;
  expression: Live2dCueExpression;
}>;

export type Live2dActivityBindings = Readonly<
  Record<Live2dActivityCue, Live2dActivityBinding>
>;

export type Live2dActivityProgress = Readonly<{
  kind: "status" | "thinking" | "tool_call" | "tool_result";
  state: "running" | "completed" | "failed";
  label: string;
  detail: string | null;
}>;

/** A deliberately small projection of the shared conversation state. */
export type Live2dActivityProjection = Readonly<{
  activeRequestId: string | null;
  statusText: string | null;
  progressItems: ReadonlyArray<Live2dActivityProgress>;
}>;

export type Live2dSettings = Readonly<{
  enabled: boolean;
  modelId: Live2dModelId;
  /** Ephemeral, native-validated URL. Never persisted from a settings draft. */
  runtimeModelPath: string | null;
  /** Ephemeral renderer handshake. Never persisted from a settings draft. */
  runtimeSessionOwner: string | null;
  runtimeGeneration: number;
  alwaysOnTop: boolean;
  quality: Live2dQuality;
  scale: number;
  replyBubbleGeometry: Live2dBubbleGeometry | null;
  statusBubbleGeometry: Live2dBubbleGeometry | null;
  bubbleFontSize: number;
  bubbleFontStyle: Live2dBubbleFontStyle;
  bubbleOpacity: number;
  bubbleBorderColor: string;
  bubbleBackgroundColor: string;
  bubbleDurationMs: number;
  idleMotion: boolean;
  pointerTracking: boolean;
  replyMotion: boolean;
  textLipSync: boolean;
  lipSyncStrength: number;
  expression: Live2dExpression;
  activityBindings: Live2dActivityBindings;
}>;

export type Live2dControl =
  | Readonly<{ kind: "reply"; text: string; animate: boolean }>
  | Readonly<{
      kind: "status";
      phase: Live2dActivityPhase | null;
      text: string | null;
    }>
  | Readonly<{ kind: "motion"; group: Live2dMotionGroup; index?: number }>
  | Readonly<{ kind: "cue"; cue: Live2dActivityCue }>
  | Readonly<{ kind: "fixedMouth"; open: boolean }>;

export type Live2dControlMessage = Readonly<{
  sequence: number;
  control: Live2dControl;
}>;

export type Live2dOverlayRuntimeStatus = Readonly<{
  status: "ready" | "failed";
  message?: string;
  sessionOwner?: string;
  generation?: number;
}>;

/** Future TTS implementations provide audio here; Live2D never owns chat input. */
export interface Live2dSpeechPort {
  speak(text: string): Promise<void>;
  stop(): void;
}

export interface Live2dMotionPort {
  play(group: Live2dMotionGroup, index?: number): Promise<void>;
}
