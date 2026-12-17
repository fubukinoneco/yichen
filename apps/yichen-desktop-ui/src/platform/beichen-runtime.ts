import type {
  BeichenActivitySnapshot,
  ActivityContextEnvelope,
  BeichenConversationAccepted,
  BeichenConversationAttachment,
  BeichenConversationAttachmentPreviewOpenResult,
  BeichenConversationCancelResult,
  BeichenConversationHistoryListResult,
  BeichenConversationHistoryMessagesResult,
  BeichenConversationInteractionDecision,
  BeichenConversationInteractionResponse,
  BeichenConversationSendRequest,
  BeichenConversationTerminalAckResult,
  BeichenConversationTerminalDelivery,
  BeichenConversationTerminalPullResult,
  BeichenFrontendEmbedInfo,
  BeichenRestartResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { AiConversationAttachment } from "../ai/ai-floating-state.js";
import type { BeichenLlmRoleStatus } from "./beichen-role-status.js";
import { CONVERSATION_CLIPBOARD_IMAGE_COMMAND, CONVERSATION_CLIPBOARD_IMAGE_INVOKE,
  encodeConversationClipboardImage, LOCAL_CLIPBOARD_IMAGE_LIMIT } from "./conversation-attachment-ingress.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type {
  BeichenLlmRoleStatus,
  BeichenModelRoleStatus,
} from "./beichen-role-status.js";

type WireConversationAttachment = BeichenConversationAttachment;

type AttachmentStageResult = Readonly<{
  attachments: ReadonlyArray<WireConversationAttachment>;
}>;

type VoiceStageResult = Readonly<{
  attachment: WireConversationAttachment;
}>;

type ScreenCaptureStageResult = VoiceStageResult;

export type VisionControlTargetKind = "display" | "window";

export type VisionControlCaptureTarget = Readonly<{
  kind: VisionControlTargetKind;
  target_id: string;
  label: string;
  bounds: Readonly<{
    x: number;
    y: number;
    width: number;
    height: number;
  }>;
  primary?: boolean;
  process_id?: number;
}>;

export type VisionControlTargetCatalog = Readonly<{
  displays: ReadonlyArray<VisionControlCaptureTarget>;
  windows: ReadonlyArray<VisionControlCaptureTarget>;
}>;

export type VisionControlTargetValidation = Readonly<{
  kind: VisionControlTargetKind;
  target_id: string;
  available: true;
}>;

export type VisionSessionResult = Readonly<{
  enabled: boolean;
  mode_name: "vision_only" | "full_control" | null;
  resolution: "720p" | "1080p" | "2k" | "4k" | null;
  target_kind: VisionControlTargetKind | null;
  target_id: string | null;
  observation_id?: string | null;
  input_grant_supported?: boolean;
  input_supported?: boolean;
  input_authorized?: boolean;
  input_active?: boolean;
  input_unavailable_reason?: string | null;
  input_stop_reason?: string | null;
}>;

export type VisionInputScope = Readonly<{
  observation_id: string;
  target_kind: VisionControlTargetKind;
  target_id: string;
}>;

type VisionControlPollReceipt =
  | Readonly<{ status: "accepted"; request_id: string; session_id: string }>
  | Readonly<{ status: "rejected"; request_id: string; code: string }>;

type VisionControlPollAdmission = VisionControlPollReceipt
  | Readonly<{ status: "unknown"; request_id: string }>;

export type BeichenSpeechSendOptions = Readonly<{
  speechInput?: boolean;
  speechOutput?: boolean;
  speechVoiceId?: string;
}>;

export type BeichenConversationModelContext = Readonly<{
  text?: string;
  attachments?: ReadonlyArray<AiConversationAttachment>;
}>;

export type BeichenInteractionResponseInput = Readonly<{
  runId: string;
  interactionId: string;
  kind: "input" | "confirmation";
  decision?: BeichenConversationInteractionDecision;
  decisionFeedback?: string;
}>;

export type AttachmentSaveAsResult = Readonly<{
  status: "saved" | "cancelled";
  transfer_id: string | null;
  target_display_name: string | null;
  size_bytes: number | null;
}>;

export type AttachmentPreview = BeichenConversationAttachmentPreviewOpenResult;

export type BeichenRuntimePhase =
  | "inactive"
  | "identity_transition"
  | "preparing_generation"
  | "starting_core"
  | "loading_normal"
  | "normal_ready"
  | "starting_repair"
  | "repair_ready"
  | "failed"
  | "stopping";

export type BeichenRecoveryIncident = Readonly<{
  schema_version: number;
  incident_id: string;
  person_id: string;
  state: "repair_required" | "repair_ready" | "publishing" | "resolved";
  diagnostic_code: string;
  component: string | null;
  logical_path: string | null;
  transaction_id: string | null;
  occurred_at_unix_ms: number;
}>;

export type BeichenRuntimeStatus = Readonly<{
  phase: BeichenRuntimePhase;
  person_id: string | null;
  identity_epoch: number | null;
  worker_generation: number | null;
  worker_mode: "normal" | "repair";
  diagnostic_code: string | null;
  incident: BeichenRecoveryIncident | null;
  retryable: boolean;
  bootstrap_stage?: string | null;
  bootstrap_component?: string | null;
  bootstrap_progress_sequence?: number | null;
}>;

export type BeichenRepairChannelTemplate = Readonly<{
  template_id: string;
  provider_id: string;
  adapter: string;
  default_base_url: string;
  auth_kind: "none" | "bearer";
}>;

export type BeichenRepairChannelRoute = Readonly<{
  template_id: string;
  channel_id: string;
  provider_id: string;
  adapter: string;
  base_url: string;
  auth_kind: "none" | "bearer";
  api_key_present: boolean;
  model_id: string;
  provider_model: string;
}>;

export type BeichenRepairChannelCatalog = Readonly<{
  contract: "beichen.repair-channel-control.v1";
  status: "ready" | "unavailable";
  conversation_available: boolean;
  diagnostic_code: string | null;
  selected_route: BeichenRepairChannelRoute | null;
  templates: ReadonlyArray<BeichenRepairChannelTemplate>;
  saved?: boolean;
  harness?: Readonly<{
    incident_id: string;
    run_id: string | null;
    run_status: string | null;
    capability_count: number;
    budget: Readonly<{
      account_id: string;
      hard_limits: Readonly<Record<string, number | null>>;
      consumed: Readonly<Record<string, number>>;
      reserved: Readonly<Record<string, number>>;
      metering_state: string;
    }> | null;
  }>;
}>;

export type BeichenRepairChannelSaveInput = Readonly<{
  template_id: string;
  base_url: string;
  api_key: string;
  model_id: string;
  provider_model: string;
}>;

export class BeichenReadinessError extends Error {
  readonly code: string;

  constructor(code: string) {
    super("Beichen runtime is not available for normal data access");
    this.name = "BeichenReadinessError";
    this.code = code;
  }
}

export type BeichenReadinessPort = Readonly<{
  readStatus: () => Promise<BeichenRuntimeStatus>;
  restart: () => Promise<unknown>;
  pause: (delayMs: number) => Promise<void>;
}>;

export const beichenRuntime = {
  activitySnapshot(): Promise<BeichenActivitySnapshot | null> {
    return invokeDesktopCommand("beichen_activity_snapshot", "beichen.activity_snapshot", {});
  },
  send(
    requestId: string,
    sessionId: string,
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    speech: BeichenSpeechSendOptions = {},
    modelContext: BeichenConversationModelContext = {},
  ): Promise<BeichenConversationAccepted> {
    const payload: BeichenConversationSendRequest & {
      speech_input: boolean;
      speech_output: boolean;
      speech_voice_id: string | null;
    } = {
      request_id: requestId,
      session_id: sessionId,
      text,
      attachments: attachments.map(toWireAttachment),
      context_text: modelContext.text ?? "",
      context_attachments: (modelContext.attachments ?? []).map(
        toWireAttachment,
      ),
      activity_context: activityContext,
      speech_input: speech.speechInput === true,
      speech_output: speech.speechOutput === true,
      speech_voice_id: speech.speechVoiceId ?? null,
    };
    return invokeDesktopCommand(
      "beichen_conversation_send",
      "beichen.conversation_send",
      payload,
    );
  },

  sendVisionControlPoll(
    requestId: string,
    observationId: string,
    snapshot: AiConversationAttachment,
    activityContext: ActivityContextEnvelope,
    contextText: string,
  ): Promise<VisionControlPollReceipt> {
    return invokeDesktopCommand(
      "beichen_vision_control_poll_send",
      "beichen.vision_control_poll_send",
      {
        request_id: requestId,
        observation_id: observationId,
        snapshot: toWireAttachment(snapshot),
        activity_context: activityContext,
        context_text: contextText,
      },
    );
  },

  readVisionControlPollAdmission(requestId: string): Promise<VisionControlPollAdmission> {
    return invokeDesktopCommand(
      "beichen_vision_control_poll_admission",
      "beichen.vision_control_poll_admission",
      { request_id: requestId },
    );
  },

  respondInteraction(
    requestId: string,
    sessionId: string,
    interaction: BeichenInteractionResponseInput,
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    speech: BeichenSpeechSendOptions = {},
    modelContext: BeichenConversationModelContext = {},
  ): Promise<BeichenConversationAccepted> {
    const interactionResponse: BeichenConversationInteractionResponse = {
      run_id: interaction.runId,
      interaction_id: interaction.interactionId,
      kind: interaction.kind,
      ...(interaction.decision === undefined
        ? {}
        : { decision: interaction.decision }),
      ...(interaction.decisionFeedback === undefined
        ? {}
        : { decision_feedback: interaction.decisionFeedback }),
    };
    const payload: BeichenConversationSendRequest = {
      request_id: requestId,
      session_id: sessionId,
      text,
      attachments: attachments.map(toWireAttachment),
      context_text: modelContext.text ?? "",
      context_attachments: (modelContext.attachments ?? []).map(
        toWireAttachment,
      ),
      activity_context: activityContext,
      speech_input: speech.speechInput === true,
      speech_output: speech.speechOutput === true,
      speech_voice_id: speech.speechVoiceId ?? null,
      interaction_response: interactionResponse,
    };
    return invokeDesktopCommand(
      "beichen_conversation_send",
      "beichen.conversation_send",
      payload,
    );
  },

  async stageVoice(
    wav: Uint8Array,
    durationMs: number,
  ): Promise<AiConversationAttachment> {
    const result = await invokeDesktopCommand<
      Readonly<{ wav_base64: string; duration_ms: number }>,
      VoiceStageResult
    >("beichen_conversation_voice_stage", "beichen.conversation_voice_stage", {
      wav_base64: bytesToBase64(wav),
      duration_ms: durationMs,
    });
    return fromWireAttachment(result.attachment);
  },

  async stageScreenCapture(
    resolution: "720p" | "1080p" | "2k" | "4k",
    targetKind: VisionControlTargetKind = "display",
    targetId: string | null = null,
    poll?: Readonly<{ observationId: string; requestId: string }>,
  ): Promise<AiConversationAttachment> {
    const result = await invokeDesktopCommand<
      Readonly<{
        resolution: string;
        target_kind: VisionControlTargetKind;
        target_id: string | null;
        poll?: Readonly<{ observation_id: string; request_id: string }>;
      }>,
      ScreenCaptureStageResult
    >(
      "beichen_conversation_screen_capture_stage",
      "beichen.conversation_screen_capture_stage",
      {
        resolution,
        target_kind: targetKind,
        target_id: targetId,
        ...(poll === undefined ? {} : { poll: { observation_id: poll.observationId, request_id: poll.requestId } }),
      },
    );
    return fromWireAttachment(result.attachment);
  },

  cacheVisionControlCapture(
    resolution: "720p" | "1080p" | "2k" | "4k",
    purpose: string,
    maxFiles: number,
    cleanupCount: number,
    targetKind: VisionControlTargetKind = "display",
    targetId: string | null = null,
  ): Promise<Readonly<{ ok: boolean }>> {
    return invokeDesktopCommand(
      "beichen_vision_control_cache_capture",
      "beichen.vision_control_cache_capture",
      {
        resolution,
        purpose,
        max_files: maxFiles,
        cleanup_count: cleanupCount,
        target_kind: targetKind,
        target_id: targetId,
      },
    );
  },

  listVisionControlTargets(): Promise<VisionControlTargetCatalog> {
    return invokeDesktopCommand(
      "beichen_vision_control_targets_list",
      "beichen.vision_control_targets_list",
      {},
    );
  },

  validateVisionControlTarget(
    kind: VisionControlTargetKind,
    targetId: string,
  ): Promise<VisionControlTargetValidation> {
    return invokeDesktopCommand(
      "beichen_vision_control_target_validate",
      "beichen.vision_control_target_validate",
      {
        target_kind: kind,
        target_id: targetId,
      },
    );
  },

  applyVisionSession(
    kind: VisionControlTargetKind,
    targetId: string,
    resolution: "720p" | "1080p" | "2k" | "4k",
  ): Promise<VisionSessionResult> {
    return invokeDesktopCommand(
      "beichen_vision_session_apply",
      "beichen.vision_session_apply",
      {
        target_kind: kind,
        target_id: targetId,
        mode_name: "vision_only",
        resolution,
      },
    );
  },

  readVisionSession(): Promise<VisionSessionResult> {
    return invokeDesktopCommand(
      "beichen_vision_session_status",
      "beichen.vision_session_status",
      {},
    );
  },

  setVisionInputAuthorized(
    scope: VisionInputScope,
    enabled: boolean,
  ): Promise<VisionSessionResult> {
    return invokeDesktopCommand(
      "beichen_vision_session_set_input_authorized",
      "beichen.vision_session_set_input_authorized",
      { ...scope, enabled },
    );
  },

  stopVisionSession(observationId?: string): Promise<VisionSessionResult> {
    return invokeDesktopCommand(
      "beichen_vision_session_stop",
      "beichen.vision_session_stop",
      observationId === undefined ? {} : { observation_id: observationId },
    );
  },

  async stageAttachments(
    itemRefs: ReadonlyArray<string>,
    sessionId?: string,
  ): Promise<ReadonlyArray<AiConversationAttachment>> {
    const result = await invokeDesktopCommand<
      Readonly<{ item_refs: ReadonlyArray<string>; session_id?: string }>,
      AttachmentStageResult
    >(
      "beichen_conversation_attachment_stage",
      "beichen.conversation_attachment_stage",
      { item_refs: itemRefs, ...(sessionId === undefined ? {} : { session_id: sessionId }) },
    );
    return result.attachments.map(fromWireAttachment);
  },

  async stagePastedImage(file: File, sessionId: string): Promise<AiConversationAttachment> {
    const image = await encodeConversationClipboardImage(file, LOCAL_CLIPBOARD_IMAGE_LIMIT);
    const result = await invokeDesktopCommand<Readonly<{ image: typeof image; destination: { kind: "beichen"; session_id: string } }>,
      Readonly<{ kind: string; attachment: WireConversationAttachment }>>(
      CONVERSATION_CLIPBOARD_IMAGE_INVOKE, CONVERSATION_CLIPBOARD_IMAGE_COMMAND,
      { image, destination: { kind: "beichen", session_id: sessionId } });
    if (result.kind !== "beichen" || result.attachment.media_kind !== "image" || result.attachment.temporary !== true ||
      result.attachment.size_bytes !== file.size || result.attachment.mime_type !== file.type)
      throw new Error("beichen.attachment_stage_failed");
    return fromWireAttachment(result.attachment);
  },

  saveAttachmentAs(attachmentId: string): Promise<AttachmentSaveAsResult> {
    return invokeDesktopCommand(
      "beichen_conversation_attachment_save_as",
      "beichen.conversation_attachment_save_as",
      { attachment_id: attachmentId },
    );
  },

  async discardAttachment(attachmentId: string): Promise<void> {
    await invokeDesktopCommand(
      "beichen_conversation_attachment_discard",
      "beichen.conversation_attachment_discard",
      { attachment_id: attachmentId },
    );
  },

  async favoriteAttachment(
    attachmentId: string,
  ): Promise<AiConversationAttachment> {
    const result = await invokeDesktopCommand<
      Readonly<{ attachment_id: string }>,
      Readonly<{ attachment: WireConversationAttachment }>
    >(
      "beichen_conversation_attachment_favorite",
      "beichen.conversation_attachment_favorite",
      { attachment_id: attachmentId },
    );
    return fromWireAttachment(result.attachment);
  },

  openAttachmentPreview(attachmentId: string): Promise<AttachmentPreview> {
    return invokeDesktopCommand(
      "beichen_conversation_attachment_preview_open",
      "beichen.conversation_attachment_preview_open",
      { attachment_id: attachmentId },
    );
  },

  async releaseAttachmentPreview(previewId: string): Promise<void> {
    await invokeDesktopCommand(
      "beichen_conversation_attachment_preview_release",
      "beichen.conversation_attachment_preview_release",
      { preview_id: previewId },
    );
  },

  cancel(requestId: string): Promise<BeichenConversationCancelResult> {
    return invokeDesktopCommand(
      "beichen_conversation_cancel",
      "beichen.conversation_cancel",
      { request_id: requestId },
    );
  },

  terminalDeliveries(): Promise<BeichenConversationTerminalPullResult> {
    return invokeDesktopCommand(
      "beichen_conversation_terminal_pull",
      "beichen.conversation_terminal_pull",
      {},
    );
  },

  acknowledgeTerminalDelivery(
    deliveryId: string,
  ): Promise<BeichenConversationTerminalAckResult> {
    return invokeDesktopCommand(
      "beichen_conversation_terminal_ack",
      "beichen.conversation_terminal_ack",
      { delivery_id: deliveryId },
    );
  },

  historySessions(
    workspaceId: string,
    cursor: number | null = null,
  ): Promise<BeichenConversationHistoryListResult> {
    return invokeDesktopCommand(
      "beichen_conversation_history_list",
      "beichen.conversation_history_list",
      { workspace_id: workspaceId, cursor },
    );
  },

  historyMessages(
    workspaceId: string,
    sessionId: string,
    cursor: number | null = null,
  ): Promise<BeichenConversationHistoryMessagesResult> {
    return invokeDesktopCommand(
      "beichen_conversation_history_messages",
      "beichen.conversation_history_messages",
      { workspace_id: workspaceId, session_id: sessionId, cursor },
    );
  },

  frontendEmbedInfo(force = false): Promise<BeichenFrontendEmbedInfo> {
    return invokeDesktopCommand(
      "beichen_frontend_embed_info",
      "beichen.frontend_embed_info",
      { force },
    );
  },

  restart(mode: "normal" | "repair" = "normal"): Promise<BeichenRestartResult> {
    return invokeDesktopCommand("beichen_restart", "beichen.restart", { mode });
  },

  runtimeStatus(): Promise<BeichenRuntimeStatus> {
    return invokeDesktopCommand(
      "beichen_runtime_status",
      "beichen.runtime_status",
      {},
    );
  },

  repairChannelCatalog(): Promise<BeichenRepairChannelCatalog> {
    return invokeDesktopCommand(
      "beichen_repair_channel_control",
      "beichen.repair_channel_control",
      {
        contract: "beichen.repair-channel-control.v1",
        command: "catalog",
      },
    );
  },

  repairChannelSave(
    channel: BeichenRepairChannelSaveInput,
  ): Promise<BeichenRepairChannelCatalog> {
    return invokeDesktopCommand(
      "beichen_repair_channel_control",
      "beichen.repair_channel_control",
      {
        contract: "beichen.repair-channel-control.v1",
        command: "save",
        channel,
      },
    );
  },

  async waitForNormalReady(
    expectedPersonId: string,
    isCurrent: () => boolean = () => true,
  ): Promise<BeichenRuntimeStatus | null> {
    return waitForBeichenNormalReady(expectedPersonId, isCurrent, {
      readStatus: () => beichenRuntime.runtimeStatus(),
      restart: () => beichenRuntime.restart(),
      pause: waitForReadinessPoll,
    });
  },

  llmRoleStatus(): Promise<BeichenLlmRoleStatus> {
    return invokeDesktopCommand(
      "beichen_llm_role_status",
      "beichen.llm_role_status",
      {},
    );
  },
};

export type BeichenSettingsFrontendPort = Readonly<{
  frontendEmbedInfo: (
    force?: boolean,
  ) => Promise<Pick<BeichenFrontendEmbedInfo, "url">>;
}>;

export async function loadBeichenSettingsFrontendUrl(
  port: BeichenSettingsFrontendPort = beichenRuntime,
): Promise<string> {
  const info = await port.frontendEmbedInfo(false);
  return info.url;
}

export type { BeichenConversationTerminalDelivery };

export async function readScopedBeichenRuntimeMode(
  expectedPersonId: string,
  isCurrent: () => boolean,
  read: () => Promise<Pick<BeichenRuntimeStatus, "person_id" | "phase" | "worker_mode">>,
): Promise<"unknown" | "normal" | "repair" | null> {
  if (!isCurrent()) return null;
  try {
    const status = await read();
    if (!isCurrent()) return null;
    if (status.person_id !== expectedPersonId) return "unknown";
    if (status.phase === "normal_ready" && status.worker_mode === "normal") return "normal";
    if (status.phase === "repair_ready" && status.worker_mode === "repair") return "repair";
  } catch {
    if (!isCurrent()) return null;
  }
  return "unknown";
}

export async function waitForBeichenNormalReady(
  expectedPersonId: string,
  isCurrent: () => boolean,
  port: BeichenReadinessPort,
): Promise<BeichenRuntimeStatus | null> {
  let retryDelayMs = 250;
  let statusReadFailures = 0;
  let inactivePollsSinceRestart = 0;

  while (isCurrent()) {
    let status: BeichenRuntimeStatus;
    try {
      status = await port.readStatus();
      statusReadFailures = 0;
    } catch (error) {
      statusReadFailures += 1;
      if (statusReadFailures >= 3) throw error;
      await port.pause(retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, 2_000);
      continue;
    }
    if (!isCurrent()) return null;

    if (status.phase === "inactive") {
      if (inactivePollsSinceRestart === 0 || inactivePollsSinceRestart >= 5) {
        await port.restart();
        inactivePollsSinceRestart = 1;
      } else {
        inactivePollsSinceRestart += 1;
      }
      await port.pause(retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, 2_000);
      continue;
    }
    inactivePollsSinceRestart = 0;

    if (status.person_id !== expectedPersonId) {
      await port.pause(retryDelayMs);
      retryDelayMs = Math.min(retryDelayMs * 2, 2_000);
      continue;
    }

    if (status.phase === "normal_ready") return status;
    if (status.phase === "repair_ready") {
      throw new BeichenReadinessError(
        stableBeichenErrorCode(
          status.diagnostic_code ?? status.incident?.diagnostic_code,
          "beichen.repair_mode_active",
        ),
      );
    }
    if (status.phase === "failed") {
      throw new BeichenReadinessError(
        stableBeichenErrorCode(
          status.diagnostic_code ?? status.incident?.diagnostic_code,
          "beichen.runtime_unavailable",
        ),
      );
    }
    await port.pause(retryDelayMs);
    retryDelayMs = Math.min(retryDelayMs * 2, 2_000);
  }
  return null;
}

export function stableBeichenErrorCode(
  cause: unknown,
  fallback = "beichen.conversation_history_unavailable",
): string {
  let candidate: unknown = cause;
  if (cause instanceof Error) {
    candidate =
      "code" in cause && typeof cause.code === "string"
        ? cause.code
        : cause.message;
  } else if (cause !== null && typeof cause === "object" && "code" in cause) {
    candidate = cause.code;
  }
  if (typeof candidate !== "string" || !isTrustedBeichenErrorCode(candidate)) {
    return fallback;
  }
  return candidate;
}

const TRUSTED_BEICHEN_ERROR_CODES = new Set([
  "beichen.agent_active_timed_out",
  "beichen.agent_model_budget_exceeded",
  "beichen.agent_model_failed",
  "beichen.agent_protocol_invalid",
  "beichen.agent_tool_budget_exceeded",
  "beichen.agent_tool_failure_limit",
  "beichen.agent_tool_loop_stalled",
  "beichen.agent_transcript_limit",
  "beichen.attachment_discard_failed",
  "beichen.attachment_limit_exceeded",
  "beichen.attachment_save_failed",
  "beichen.attachment_stage_failed",
  "beichen.attachment_too_large",
  "beichen.conversation_busy",
  "beichen.conversation_failed",
  "beichen.conversation_history_busy",
  "beichen.conversation_history_unavailable",
  "beichen.conversation_queue_full",
  "beichen.conversation_submit_failed",
  "beichen.conversation_timed_out",
  "beichen.frontend_unavailable",
  "beichen.identity_not_bound",
  "beichen.identity_owner_mismatch",
  "beichen.llm_role_status_busy",
  "beichen.model_invocation_timed_out",
  "beichen.not_ready",
  "beichen.not_running",
  "beichen.operation_busy",
  "beichen.personal_mode_required",
  "beichen.repair_attachments_forbidden",
  "beichen.repair_channel_control_unavailable",
  "beichen.repair_channel_save_failed",
  "beichen.repair_channel_unavailable",
  "beichen.repair_guidance_unavailable",
  "beichen.repair_mode_active",
  "beichen.repair_mode_required",
  "beichen.repair_mode_restricted",
  "beichen.repair_speech_forbidden",
  "beichen.repair_start_failed",
  "beichen.request_cancelled",
  "beichen.request_failed",
  "beichen.request_not_found",
  "beichen.request_owner_mismatch",
  "beichen.request_timed_out",
  "beichen.restart_failed",
  "beichen.runtime_status_unavailable",
  "beichen.runtime_unavailable",
  "beichen.shutdown_timed_out",
  "beichen.speech_attachment_required",
  "beichen.speech_attachment_unavailable",
  "beichen.speech_flags_invalid",
  "beichen.speech_transcription_empty",
  "beichen.speech_voice_invalid",
  "beichen.state_unavailable",
  "beichen.tool_execution_timed_out",
  "beichen.tool_gateway_unavailable",
  "beichen.vision_control_target_unavailable",
  "sidecar.request_cancelled",
  "speech.audio_invalid",
  "speech.audio_unavailable",
  "speech.inference_cancelled",
  "speech.inference_timed_out",
  "speech.stt_disabled",
  "speech.tts_disabled",
]);

function isTrustedBeichenErrorCode(code: string): boolean {
  return (
    code.length <= 128 &&
    /^[a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+$/.test(code) &&
    TRUSTED_BEICHEN_ERROR_CODES.has(code)
  );
}

function waitForReadinessPoll(delayMs: number): Promise<void> {
  return new Promise((resolve) => {
    globalThis.setTimeout(resolve, delayMs);
  });
}

function toWireAttachment(
  attachment: AiConversationAttachment,
): WireConversationAttachment {
  return {
    attachment_id: attachment.attachmentId,
    transfer_id: attachment.transferId,
    display_name: attachment.displayName,
    media_kind: attachment.mediaKind,
    mime_type: attachment.mimeType,
    ...(attachment.metadata === undefined ? {} : { metadata: attachment.metadata }),
    size_bytes: attachment.sizeBytes,
    temporary: attachment.temporary,
    capabilities: [...attachment.capabilities],
  };
}

export function fromWireAttachment(
  attachment: WireConversationAttachment,
): AiConversationAttachment {
  return {
    attachmentId: attachment.attachment_id,
    transferId: attachment.transfer_id,
    displayName: attachment.display_name,
    mediaKind: attachment.media_kind,
    mimeType: attachment.mime_type,
    ...(attachment.metadata == null ? {} : { metadata: attachment.metadata }),
    sizeBytes: attachment.size_bytes,
    temporary: attachment.temporary,
    capabilities: attachment.capabilities,
  };
}

function bytesToBase64(value: Uint8Array): string {
  const chunkSize = 0x8000;
  let binary = "";
  for (let offset = 0; offset < value.length; offset += chunkSize) {
    binary += String.fromCharCode(
      ...value.subarray(offset, offset + chunkSize),
    );
  }
  return window.btoa(binary);
}
