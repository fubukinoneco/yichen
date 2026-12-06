import assert from "node:assert/strict";
import test from "node:test";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createInteractiveVoiceRuntime, VOICE_CHUNK_BYTES, VOICE_OUTPUT_BYTES, VOICE_PART_BYTES, VOICE_SPEAK_TEXT_BYTES,
  type InteractiveVoiceRequest, type InteractiveVoiceRuntime,
} from "../src/platform/interactive-voice-runtime.js";
import { InteractiveVoiceClient, interactiveSpeechChunks } from "../src/speech/interactive-voice-client.js";
import { VoicePcmBuffer } from "../src/speech/voice-buffer.js";

const scope = { project_id: "a".repeat(32), conversation_id: "b".repeat(32) };
const request_id = "c".repeat(32);
const status = {
  stt_enabled: true, tts_enabled: true, stt_available: true, tts_available: true,
  max_chunk_bytes: VOICE_CHUNK_BYTES, max_part_bytes: VOICE_PART_BYTES, max_duration_ms: 60_000,
};
const completed = { request_id, operation: "speech_to_text", state: "completed", text: "verified local text" } as const;
const receiptError = { code: "llm.interactive.voice_response_unconfirmed" };

function recording() {
  const pcm = new VoicePcmBuffer();
  pcm.append(new Float32Array(16_000 * 9).fill(0.25), 16_000, true);
  const result = pcm.finish();
  assert.ok(result);
  return result;
}

test("voice wire confirms only exact scoped receipts and bounded typed payloads", async () => {
  let value: unknown = status;
  const calls: { name: string; operation: string; payload: unknown }[] = [];
  const runtime = createInteractiveVoiceRuntime(async (name, operation, payload) => { calls.push({ name, operation, payload }); return value; });
  assert.deepEqual(await runtime.status(scope), status);
  assert.deepEqual(calls[0], { name: "llm_interactive_voice_status", operation: "llm.interactive.voice.status", payload: scope });
  for (const request of [{ ...completed, request_id: "d".repeat(32) }, { ...completed, state: "staging" },
    { ...completed, operation: "text_to_speech" }, { ...completed, text: "" }, { ...completed, audio_base64: "YQ==" }]) {
    value = request;
    await assert.rejects(runtime.transcribe({ ...scope, request_id }), receiptError);
  }
  value = completed;
  assert.deepEqual(await runtime.transcribe({ ...scope, request_id }), completed);
  value = { ...status, max_chunk_bytes: VOICE_CHUNK_BYTES + 1 };
  await assert.rejects(runtime.status(scope), receiptError);
  value = { ...status, request: completed };
  await assert.rejects(runtime.status(scope), receiptError);
  assert.deepEqual((await runtime.status(scope, request_id)).request, completed);
  value = { request_id, received_bytes: 2, total_bytes: 4, complete: true };
  await assert.rejects(runtime.stage({ ...scope, request_id, offset: 0, total_bytes: 4,
    duration_ms: 1, sha256: "f".repeat(64), chunk_base64: "YWI=" }), receiptError);
  const tts = { request_id, operation: "text_to_speech", state: "completed", mime_type: "audio/wav" };
  value = { ...tts, audio_base64: Buffer.alloc(VOICE_OUTPUT_BYTES + 1).toString("base64") };
  await assert.rejects(runtime.speak({ ...scope, request_id, text: "reply" }), receiptError);
  value = { ...tts, audio_base64: "YQ==", mime_type: "text/html" };
  await assert.rejects(runtime.speak({ ...scope, request_id, text: "reply" }), receiptError);
});

test("lost STT admission is only checked by original id; retained retry never sends twice", async () => {
  const raw = recording();
  const expected = raw.parts[0]?.wav;
  assert.ok(expected);
  const upload: Buffer[] = [];
  const offsets: number[] = [];
  let admits = 0, reads = 0, resultsReady = false;
  const runtime: InteractiveVoiceRuntime = {
    status: async (_, id) => {
      if (id === undefined) return status;
      assert.equal(id, request_id);
      reads += 1;
      return resultsReady ? { ...status, stt_available: false, request: completed } : status;
    },
    stage: async (input) => {
      assert.deepEqual({ project_id: input.project_id, conversation_id: input.conversation_id, request_id: input.request_id }, { ...scope, request_id });
      const chunk = Buffer.from(input.chunk_base64, "base64");
      assert.ok(chunk.length <= VOICE_CHUNK_BYTES);
      upload.push(chunk);
      offsets.push(input.offset);
      const received_bytes = input.offset + chunk.length;
      return { request_id, received_bytes, total_bytes: input.total_bytes, complete: received_bytes === input.total_bytes };
    },
    transcribe: async (input) => {
      assert.deepEqual(input, { ...scope, request_id });
      admits += 1;
      throw new DesktopRuntimeError("ipc.invalid_response_envelope", "");
    },
    speak: async () => assert.fail("dictation started TTS"),
    discard: async (input) => {
      assert.deepEqual(input, { ...scope, request_id, operation: "speech_to_text" });
      return { request_id, operation: "speech_to_text", state: "discarded" };
    },
  };
  const client = new InteractiveVoiceClient(runtime, scope, () => request_id, async () => {});
  const signal = new AbortController().signal;
  await assert.rejects(client.transcribe(raw, signal), /speech.voice_response_unconfirmed/u);
  assert.equal(reads, 4);
  assert.deepEqual(offsets, [0, VOICE_CHUNK_BYTES]);
  assert.deepEqual(Buffer.concat(upload), Buffer.from(expected));
  resultsReady = true;
  assert.equal(await client.transcribe(raw, signal), completed.text);
  assert.equal(await client.transcribe(raw, signal), completed.text);
  assert.equal(admits, 1);
  assert.equal(reads, 5);
});

test("only a proved preadmission busy result can explicitly retry the same STT key", async () => {
  const ids: string[] = [];
  let chunks = 0;
  const runtime: InteractiveVoiceRuntime = {
    status: async () => status,
    stage: async (input) => {
      chunks += 1;
      const received_bytes = input.offset + Buffer.from(input.chunk_base64, "base64").length;
      return { request_id, received_bytes, total_bytes: input.total_bytes, complete: received_bytes === input.total_bytes };
    },
    transcribe: async (input) => {
      ids.push(input.request_id);
      if (ids.length === 1) throw new DesktopRuntimeError("llm.interactive.voice.busy", "");
      return completed;
    },
    speak: async () => assert.fail("dictation started TTS"),
    discard: async () => ({ request_id, operation: "speech_to_text", state: "discarded" }),
  };
  const client = new InteractiveVoiceClient(runtime, scope, () => request_id);
  const raw = recording();
  const signal = new AbortController().signal;
  await assert.rejects(client.transcribe(raw, signal), { code: "llm.interactive.voice.busy" });
  assert.equal(await client.transcribe(raw, signal), completed.text);
  assert.deepEqual(ids, [request_id, request_id]);
  assert.equal(chunks, 2);
});

test("stopping a lost TTS request releases UI immediately and discards the exact effect only once", async () => {
  let settle!: (value: InteractiveVoiceRequest) => void, start!: () => void;
  const started = new Promise<void>((resolve) => { start = resolve; });
  const pending = new Promise<InteractiveVoiceRequest>((resolve) => { settle = resolve; });
  const discards: unknown[] = [];
  let calls = 0;
  const runtime: InteractiveVoiceRuntime = {
    status: async () => assert.fail("stopped speech was polled"),
    stage: async () => assert.fail("TTS staged audio"),
    transcribe: async () => assert.fail("TTS transcribed"),
    speak: async (input) => { assert.deepEqual(input, { ...scope, request_id, text: "reply" }); calls += 1; start(); return pending; },
    discard: async (input) => { discards.push(input); return { request_id, operation: "text_to_speech", state: "discarded" }; },
  };
  const controller = new AbortController();
  const client = new InteractiveVoiceClient(runtime, scope, () => request_id);
  const speaking = client.speak("reply", controller.signal);
  await started;
  controller.abort();
  const discarding = client.discard();
  await assert.rejects(speaking, /speech.capture_cancelled/u);
  await discarding;
  settle({ request_id, operation: "text_to_speech", state: "pending" });
  assert.deepEqual(discards, [{ ...scope, request_id, operation: "text_to_speech" }]);
  assert.equal(calls, 1);
});

test("long speech replies preserve Unicode and fit the provider UTF-8 text limit per part", () => {
  const reply = `${"\u4f60".repeat(1600)}\u3002${"\u{1F642}".repeat(1040)}!\nLast sentence.`;
  const parts = interactiveSpeechChunks(`  ${reply}  `);
  assert.ok(parts.length > 2);
  assert.equal(parts.join(""), reply);
  assert.ok(parts.every((part) => part.trim().length > 0 && Buffer.byteLength(part) <= VOICE_SPEAK_TEXT_BYTES));
});
