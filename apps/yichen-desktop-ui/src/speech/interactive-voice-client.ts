import { conversationSessionMutationId } from "../platform/conversation-session-runtime.js";
import { DesktopRuntimeError } from "../platform/ipc-client.js";
import { VOICE_SPEAK_TEXT_BYTES, voiceAdmissionRetryable, type InteractiveVoiceOperation,
  type InteractiveVoiceRequest, type InteractiveVoiceRuntime, type InteractiveVoiceStatus } from "../platform/interactive-voice-runtime.js";
import type { InteractiveConversationRef } from "../platform/interactive-conversation-runtime.js";
import { validateVoiceParts, type VoiceRecording, type VoiceRecordingPart } from "./voice-buffer.js";

export function voiceAbort(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("speech.capture_cancelled");
}
export function voiceDelay(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    voiceAbort(signal);
    const cancel = () => { clearTimeout(timer); signal.removeEventListener("abort", cancel); reject(new Error("speech.capture_cancelled")); };
    const timer = setTimeout(() => { signal.removeEventListener("abort", cancel); resolve(); }, ms);
    signal.addEventListener("abort", cancel, { once: true });
  });
}

export async function voiceCall<T>(signal: AbortSignal, call: () => Promise<T>): Promise<T> {
  voiceAbort(signal);
  let cancel: (() => void) | undefined;
  const cancelled = new Promise<never>((_resolve, reject) => {
    cancel = () => reject(new Error("speech.capture_cancelled"));
    signal.addEventListener("abort", cancel, { once: true });
  });
  try { return await Promise.race([Promise.resolve().then(() => { voiceAbort(signal); return call(); }), cancelled]); }
  finally { if (cancel !== undefined) signal.removeEventListener("abort", cancel); }
}

export function requireWorkbenchVoice(status: InteractiveVoiceStatus, continuous = false): void {
  if (!status.stt_enabled && continuous && !status.tts_enabled) throw new Error("speech.voice_switches_off");
  if (!status.stt_enabled) throw new Error("speech.workbench_stt_disabled");
  if (continuous && !status.tts_enabled) throw new Error("speech.workbench_tts_disabled");
  if (!status.stt_available) throw new Error("speech.stt_unavailable");
  if (continuous && !status.tts_available) throw new Error("speech.workbench_tts_unavailable");
}

function base64(bytes: Uint8Array): string {
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += 8192) binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
  return btoa(binary);
}

const utf8 = new TextEncoder();
export function interactiveSpeechChunks(text: string): string[] {
  const chunks: string[] = [];
  let part = "", size = 0;
  const flush = () => { if (part.trim()) chunks.push(part); part = ""; size = 0; };
  for (const sentence of text.trim().match(/[^\u3002\uff01\uff1f.!?\n]+[\u3002\uff01\uff1f.!?\n]*|[\u3002\uff01\uff1f.!?\n]+/gu) ?? []) {
    const sentenceSize = utf8.encode(sentence).length;
    if (size > 0 && size + sentenceSize > VOICE_SPEAK_TEXT_BYTES) flush();
    if (sentenceSize <= VOICE_SPEAK_TEXT_BYTES) { part += sentence; size += sentenceSize; continue; }
    for (const character of sentence) {
      const bytes = utf8.encode(character).length;
      if (size + bytes > VOICE_SPEAK_TEXT_BYTES) flush();
      part += character;
      size += bytes;
    }
  }
  flush();
  return chunks;
}

type PartOperation = { id: string; offset: number; admitted: boolean; uncertain: boolean; text?: string; digest?: string };

/** A retained recording reuses its original IDs, including after a lost admission reply. */
export class InteractiveVoiceClient {
  private readonly parts = new WeakMap<VoiceRecordingPart, PartOperation>();
  private readonly owned = new Map<string, InteractiveVoiceOperation>();
  private readonly releasing = new Map<string, Promise<void>>();
  constructor(private readonly runtime: InteractiveVoiceRuntime, private readonly scope: InteractiveConversationRef,
    private readonly id: () => string = conversationSessionMutationId,
    private readonly delay = voiceDelay) {}

  async transcribe(recording: VoiceRecording, signal: AbortSignal): Promise<string> {
    validateVoiceParts(recording.parts);
    const texts: string[] = [];
    let limits: InteractiveVoiceStatus | undefined;
    for (const part of recording.parts) {
      voiceAbort(signal);
      let operation = this.parts.get(part);
      if (operation === undefined) {
        operation = { id: this.id(), offset: 0, admitted: false, uncertain: false };
        this.parts.set(part, operation);
        this.owned.set(operation.id, "speech_to_text");
      }
      if (operation.text !== undefined) { texts.push(operation.text); continue; }
      let receipt: InteractiveVoiceRequest | undefined;
      if (!operation.admitted) {
        limits ??= await voiceCall(signal, () => this.runtime.status(this.scope));
        requireWorkbenchVoice(limits);
        if (part.wav.length > limits.max_part_bytes || part.durationMs > limits.max_duration_ms) throw new Error("speech.recording_invalid");
        const owned = operation;
        const request = { ...this.scope, request_id: owned.id };
        const digest = owned.digest ??= Array.from(new Uint8Array(await voiceCall(signal,
          () => crypto.subtle.digest("SHA-256", Uint8Array.from(part.wav)))),
          (byte) => byte.toString(16).padStart(2, "0")).join("");
        while (owned.offset < part.wav.length) {
          const offset = owned.offset, end = Math.min(part.wav.length, offset + limits.max_chunk_bytes);
          const result = await voiceCall(signal, () => this.runtime.stage({ ...request, offset,
            total_bytes: part.wav.length, duration_ms: part.durationMs, sha256: digest,
            chunk_base64: base64(part.wav.subarray(offset, end)) }));
          if (result.received_bytes < end || result.received_bytes > part.wav.length) throw new Error("speech.voice_response_unconfirmed");
          owned.offset = result.received_bytes;
        }
        voiceAbort(signal);
        if (!owned.admitted) {
          owned.admitted = true;
          owned.uncertain = true;
          try {
            receipt = await voiceCall(signal, () => this.runtime.transcribe(request));
            owned.uncertain = false;
          } catch (error) {
            voiceAbort(signal);
            if (voiceAdmissionRetryable(error)) { owned.admitted = false; owned.uncertain = false; throw error; }
            // A lost admission can have reached the provider. Do not submit again.
          }
        }
      }
      const result = await this.wait(operation.id, "speech_to_text", signal, operation.uncertain, receipt);
      if (result.text === undefined) throw new Error("speech.voice_response_unconfirmed");
      operation.text = result.text;
      texts.push(operation.text);
      void this.discardOne(operation.id, "speech_to_text");
    }
    return texts.join("\n");
  }

  async speak(text: string, signal: AbortSignal): Promise<Readonly<{ bytes: Uint8Array<ArrayBuffer>; mime: string }>> {
    voiceAbort(signal);
    if (!text.trim() || utf8.encode(text).length > VOICE_SPEAK_TEXT_BYTES) throw new Error("speech.voice_text_invalid");
    const id = this.id();
    this.owned.set(id, "text_to_speech");
    try {
      let receipt: InteractiveVoiceRequest | undefined;
      try { receipt = await voiceCall(signal, () => this.runtime.speak({ ...this.scope, request_id: id, text })); }
      catch (error) { voiceAbort(signal); if (voiceAdmissionRetryable(error)) throw error; }
      const result = await this.wait(id, "text_to_speech", signal, receipt === undefined, receipt);
      if (result.audio_base64 === undefined || result.mime_type === undefined) throw new Error("speech.voice_response_unconfirmed");
      return { bytes: Uint8Array.from(atob(result.audio_base64), (character) => character.charCodeAt(0)), mime: result.mime_type };
    } finally { void this.discardOne(id, "text_to_speech"); }
  }

  async discard(): Promise<void> {
    await Promise.all([...this.owned].map(([id, operation]) => this.discardOne(id, operation)));
  }

  private discardOne(id: string, operation: InteractiveVoiceOperation): Promise<void> {
    const existing = this.releasing.get(id);
    if (existing !== undefined) return existing;
    const release = Promise.resolve().then(() => this.runtime.discard({ ...this.scope, request_id: id, operation }))
      .then(() => { this.owned.delete(id); }, () => { /* Keep the key for later cleanup. */ })
      .finally(() => { this.releasing.delete(id); });
    this.releasing.set(id, release);
    return release;
  }

  private async wait(id: string, operation: InteractiveVoiceOperation, signal: AbortSignal,
    uncertain: boolean, initial?: InteractiveVoiceRequest): Promise<InteractiveVoiceRequest> {
    let missing = 0;
    for (let attempt = 0; attempt < 120; attempt += 1) {
      voiceAbort(signal);
      const result = attempt === 0 && initial !== undefined ? initial
        : (await voiceCall(signal, () => this.runtime.status(this.scope, id))).request;
      voiceAbort(signal);
      if (result === undefined || result.state === "staging") {
        if (!uncertain || ++missing >= 4) throw new Error("speech.voice_response_unconfirmed");
        await this.delay(1000, signal);
        continue;
      }
      if (result.operation !== operation) throw new Error("speech.voice_response_unconfirmed");
      if (result.state === "completed") return result;
      if (result.state !== "pending") {
        if (result.code !== undefined) throw new DesktopRuntimeError(result.code, "");
        throw new Error(`speech.voice_${result.state}`);
      }
      uncertain = false;
      await this.delay(1000, signal);
    }
    throw new Error("speech.voice_result_pending");
  }
}
