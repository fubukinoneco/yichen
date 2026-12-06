import { validateVoiceParts, type VoiceRecordingPart } from "./voice-buffer.js";

export type ScopedVoiceSubmission = Readonly<{
  sessionId: string;
  isCurrent: () => boolean;
  onRequest: (requestId: string) => void;
}>;

// Native returns these before enqueuing the conversation worker.
export function nativeVoiceAdmissionFailure(code: string): "deferred" | "rejected" | "unknown" {
  switch (code) {
    case "beichen.conversation_queue_full":
    case "beichen.conversation_session_busy":
    case "beichen.operation_busy":
    case "beichen.profile_transition":
      return "deferred";
    case "beichen.conversation_session_closed":
    case "beichen.conversation_session_denied":
    case "beichen.conversation_session_invalid":
    case "beichen.conversation_session_not_found":
    case "beichen.conversation_session_source_unavailable":
    case "beichen.not_ready":
    case "beichen.not_running":
    case "beichen.personal_mode_required":
    case "beichen.repair_attachments_forbidden":
    case "beichen.repair_speech_forbidden":
      return "rejected";
    default:
      return "unknown";
  }
}

export async function stageVoiceParts<T>(parts: ReadonlyArray<VoiceRecordingPart>, ports: Readonly<{
  stage: (wav: Uint8Array, durationMs: number) => Promise<T>;
  discard: (attachment: T) => Promise<void>;
  isCurrent: () => boolean;
}>): Promise<ReadonlyArray<T>> {
  validateVoiceParts(parts);
  const attachments: T[] = [];
  try {
    for (const part of parts) {
      if (!ports.isCurrent()) throw new Error("speech.capture_cancelled");
      attachments.push(await ports.stage(part.wav, part.durationMs));
    }
    if (!ports.isCurrent()) throw new Error("speech.capture_cancelled");
    return attachments;
  } catch (error) {
    for (const attachment of attachments) await ports.discard(attachment).catch(() => undefined);
    throw error;
  }
}
