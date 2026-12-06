import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";
import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";

export const VOICE_CHUNK_BYTES = 262144;
export const VOICE_PART_BYTES = 2097152;
export const VOICE_OUTPUT_BYTES = 512 * 1024;
export const VOICE_SPEAK_TEXT_BYTES = 4000;
export type InteractiveVoiceOperation = "speech_to_text" | "text_to_speech";
export type InteractiveVoiceRequest = Readonly<{
  request_id: string; operation: InteractiveVoiceOperation;
  state: "staging" | "pending" | "completed" | "failed" | "unknown" | "discarded";
  code?: string; text?: string; audio_base64?: string; mime_type?: "audio/wav" | "audio/mpeg";
}>;
export type InteractiveVoiceStatus = Readonly<{
  stt_enabled: boolean; tts_enabled: boolean;
  stt_available: boolean; tts_available: boolean;
  max_chunk_bytes: number; max_part_bytes: number; max_duration_ms: number;
  request?: InteractiveVoiceRequest;
}>;
type Request = InteractiveConversationRef & Readonly<{ request_id: string }>;
type ChunkReceipt = Readonly<{ request_id: string; received_bytes: number; total_bytes: number; complete: boolean }>;
export type InteractiveVoiceRuntime = Readonly<{
  status: (scope: InteractiveConversationRef, requestId?: string) => Promise<InteractiveVoiceStatus>;
  stage: (request: Request & Readonly<{ offset: number; total_bytes: number; duration_ms: number; sha256: string; chunk_base64: string }>) =>
    Promise<ChunkReceipt>;
  transcribe: (request: Request) => Promise<InteractiveVoiceRequest>;
  speak: (request: Request & Readonly<{ text: string }>) => Promise<InteractiveVoiceRequest>;
  discard: (request: Request & Readonly<{ operation: InteractiveVoiceOperation }>) => Promise<InteractiveVoiceRequest>;
}>;
type Invoke = <Request>(name: string, operation: string, payload: Request) => Promise<unknown>;
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function invalid(): never { throw new DesktopRuntimeError("llm.interactive.voice_response_unconfirmed", ""); }
function positive(value: unknown): value is number { return typeof value === "number" && Number.isSafeInteger(value) && value > 0; }
function base64Bytes(value: string, limit: number): number | null {
  if (value.length === 0 || value.length > Math.ceil(limit / 3) * 4 || value.length % 4 !== 0 ||
    !/^[A-Za-z0-9+/]+={0,2}$/u.test(value)) return null;
  const count = value.length / 4 * 3 - (value.endsWith("==") ? 2 : value.endsWith("=") ? 1 : 0);
  return count <= limit ? count : null;
}

function checkedRequest(value: unknown, id: string, expected?: InteractiveVoiceOperation): InteractiveVoiceRequest {
  if (!object(value) || value.request_id !== id ||
    (value.operation !== "speech_to_text" && value.operation !== "text_to_speech") ||
    (expected !== undefined && value.operation !== expected)) return invalid();
  const { operation, state, code, text, audio_base64, mime_type } = value;
  if (state !== "staging" && state !== "pending" && state !== "completed" && state !== "failed" && state !== "unknown" && state !== "discarded")
    return invalid();
  if (code !== undefined && (typeof code !== "string" || !/^[a-z0-9_.-]{1,128}$/u.test(code))) return invalid();
  const receipt: InteractiveVoiceRequest = { request_id: id, operation, state, ...(code === undefined ? {} : { code }) };
  if (state !== "completed") {
    if (text !== undefined || audio_base64 !== undefined || mime_type !== undefined) return invalid();
    return receipt;
  }
  if (operation === "speech_to_text") {
    if (typeof text !== "string" || !text.trim() || new TextEncoder().encode(text).length > 24000 ||
      audio_base64 !== undefined || mime_type !== undefined) return invalid();
    return { ...receipt, text };
  }
  if (text !== undefined || typeof audio_base64 !== "string" || base64Bytes(audio_base64, VOICE_OUTPUT_BYTES) === null ||
    (mime_type !== "audio/wav" && mime_type !== "audio/mpeg")) return invalid();
  return { ...receipt, audio_base64, mime_type };
}

export function voiceAdmissionRetryable(error: unknown): boolean {
  // Only these backend failures prove this invocation did not admit an effect.
  return error instanceof DesktopRuntimeError && (error.code === "llm.interactive.voice.busy" ||
    error.code === "llm.interactive.voice.model_unavailable" || error.code === "llm.interactive.voice.stt_disabled" ||
    error.code === "llm.interactive.voice.tts_disabled" || error.code === "llm.interactive.voice.settings_unavailable");
}

export function createInteractiveVoiceRuntime(invoke: Invoke): InteractiveVoiceRuntime {
  const command = (verb: string, payload: unknown) => invoke(`llm_interactive_voice_${verb}`, `llm.interactive.voice.${verb}`, payload);
  return {
    async status(scope, requestId) {
      const result = await command("status", { ...scope, ...(requestId === undefined ? {} : { request_id: requestId }) });
      if (!object(result) || typeof result.stt_available !== "boolean" || typeof result.tts_available !== "boolean" ||
        typeof result.stt_enabled !== "boolean" || typeof result.tts_enabled !== "boolean" ||
        (result.stt_available && !result.stt_enabled) || (result.tts_available && !result.tts_enabled) ||
        !positive(result.max_chunk_bytes) || result.max_chunk_bytes > VOICE_CHUNK_BYTES ||
        !positive(result.max_part_bytes) || result.max_part_bytes > VOICE_PART_BYTES ||
        !positive(result.max_duration_ms) || result.max_duration_ms > 60000) return invalid();
      const request = result.request === undefined ? undefined
        : requestId === undefined ? invalid() : checkedRequest(result.request, requestId);
      return { stt_enabled: result.stt_enabled, tts_enabled: result.tts_enabled,
        stt_available: result.stt_available, tts_available: result.tts_available, max_chunk_bytes: result.max_chunk_bytes,
        max_part_bytes: result.max_part_bytes, max_duration_ms: result.max_duration_ms, ...(request === undefined ? {} : { request }) };
    },
    async stage(request) {
      const count = base64Bytes(request.chunk_base64, VOICE_CHUNK_BYTES);
      if (count === null) return invalid();
      const result = await command("stage_chunk", request);
      if (!object(result) || result.request_id !== request.request_id || result.total_bytes !== request.total_bytes ||
        !positive(result.received_bytes) || result.received_bytes < request.offset + count ||
        result.received_bytes > request.total_bytes || result.complete !== (result.received_bytes === request.total_bytes)) return invalid();
      return { request_id: request.request_id, received_bytes: result.received_bytes, total_bytes: request.total_bytes,
        complete: result.received_bytes === request.total_bytes };
    },
    async transcribe(request) {
      const result = checkedRequest(await command("transcribe", request), request.request_id, "speech_to_text");
      return result.state === "staging" ? invalid() : result;
    },
    async speak(request) {
      const result = checkedRequest(await command("speak", request), request.request_id, "text_to_speech");
      return result.state === "staging" ? invalid() : result;
    },
    async discard(request) {
      const result = checkedRequest(await command("discard", request), request.request_id, request.operation);
      return result.state !== "discarded" ? invalid() : result;
    },
  };
}

export const interactiveVoiceRuntime = createInteractiveVoiceRuntime(invokeDesktopCommand);
