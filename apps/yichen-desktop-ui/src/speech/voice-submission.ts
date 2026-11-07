import { validateVoiceParts, type VoiceRecordingPart } from "./voice-buffer.js";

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
