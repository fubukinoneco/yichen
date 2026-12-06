import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as nextTurn } from "node:timers/promises";
import { aiFloatingReducer, initialAiFloatingState, pendingNativeVoiceReplies, type AiConversationAttachment } from "../src/ai/ai-floating-state.js";
import { VoicePcmBuffer, VOICE_MAX_PARTS, VOICE_PART_SECONDS, validateVoiceParts, type VoiceRecording } from "../src/speech/voice-buffer.js";
import { VoiceSilenceGate } from "../src/speech/audio-capture.js";
import { VoiceOwnership } from "../src/speech/voice-ownership.js";
import { ManualVoiceController, type ManualVoiceStatus } from "../src/speech/manual-voice-controller.js";
import { AutomaticVoiceController, MAX_QUEUED_VOICE_RECORDINGS, type AutomaticVoicePorts, type AutomaticVoiceStatus } from "../src/speech/automatic-voice-controller.js";
import { automaticVoiceDefaults, AutomaticVoicePreferenceStore, normalizeAutomaticVoicePreferences } from "../src/speech/automatic-voice-preferences.js";
import { nativeVoiceAdmissionFailure, stageVoiceParts } from "../src/speech/voice-submission.js";
import { generatedDing, playAudioToEnd } from "../src/speech/wake-cues.js";
import { AutomaticVoiceReplyPlayer, VoiceReplyClaims } from "../src/speech/automatic-voice-replies.js";
import { WakeEventSignal } from "../src/platform/voice-wake-runtime.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
async function settle() { for (let index = 0; index < 16; index += 1) await Promise.resolve(); }
function memoryStorage(values: Map<string, string>, onRead?: (key: string) => void): Storage {
  return {
    get length() { return values.size; },
    clear() { values.clear(); },
    getItem(key) { onRead?.(key); return values.get(key) ?? null; },
    key(index) { return [...values.keys()][index] ?? null; },
    removeItem(key) { values.delete(key); },
    setItem(key, value) { values.set(key, value); },
  };
}
function recording(): VoiceRecording {
  const buffer = new VoicePcmBuffer();
  buffer.append(new Float32Array(16_000).fill(0.2), 16_000, true);
  return buffer.finish()!;
}

test("voice silence is five real silent seconds, never a five- or thirty-second speech cap", () => {
  const gate = new VoiceSilenceGate();
  const speech = new Float32Array(1600).fill(0.2);
  const silence = new Float32Array(1600);
  for (let index = 0; index < 700; index += 1) assert.notEqual(gate.accept(speech, 16_000), "finished");
  for (let index = 0; index < 49; index += 1) assert.notEqual(gate.accept(silence, 16_000), "finished");
  assert.equal(gate.accept(speech, 16_000), "speech");
  for (let index = 0; index < 49; index += 1) assert.equal(gate.accept(silence, 16_000), "silence");
  assert.equal(gate.accept(silence, 16_000), "finished");
  const emptyWake = new VoiceSilenceGate(5_000, true);
  for (let index = 0; index < 49; index += 1) assert.equal(emptyWake.accept(silence, 16_000), "waiting");
  assert.equal(emptyWake.accept(silence, 16_000), "finished");
});

test("long speech retains the exact post-60-second tail in bounded ingress parts", () => {
  const buffer = new VoicePcmBuffer();
  buffer.append(new Float32Array(16_000 * 130).fill(0.2), 16_000, true);
  const result = buffer.finish()!;
  assert.equal(result.durationMs, 130_000);
  assert.deepEqual(result.parts.map((part) => part.durationMs), [60_000, 60_000, 10_000]);
  assert.equal(result.parts.reduce((sum, part) => sum + (part.wav.byteLength - 44) / 2, 0), 130 * 16_000);
  assert.equal(result.limitReached, false);
  validateVoiceParts(result.parts);
});

test("48 kHz capture preserves fractional resampling across frames instead of losing a tail per frame", () => {
  const buffer = new VoicePcmBuffer();
  const sourceSamples = 48_000 * 130;
  for (let offset = 0; offset < sourceSamples; offset += 4096) {
    buffer.append(new Float32Array(Math.min(4096, sourceSamples - offset)).fill(0.2), 48_000, true);
  }
  const result = buffer.finish()!;
  assert.equal(result.durationMs, 130_000);
  assert.equal(result.parts.reduce((sum, part) => sum + (part.wav.byteLength - 44) / 2, 0), 130 * 16_000);
});

test("resampling carry snapshots reused and shared input frames into owned samples", () => {
  for (const sourceBuffer of [new ArrayBuffer(4096 * 4), new SharedArrayBuffer(4096 * 4)]) {
    const buffer = new VoicePcmBuffer();
    const first = new Float32Array(sourceBuffer).fill(0.2);
    buffer.append(first, 48_000, true);
    first.fill(-0.6);
    buffer.append(new Float32Array(48_000 - first.length).fill(0.2), 48_000, true);
    const result = buffer.finish()!;
    const wav = result.parts[0]!.wav;
    assert.equal(result.durationMs, 1000);
    assert.equal((wav.byteLength - 44) / 2, 16_000);
    const pcm = new DataView(wav.buffer, wav.byteOffset, wav.byteLength);
    assert.equal(pcm.getInt16(44 + Math.floor(first.length / 3) * 2, true), Math.trunc(0.2 * 32767));
  }
});

test("the visible sixteen-part limit seals all captured audio instead of discarding a hidden tail", () => {
  const buffer = new VoicePcmBuffer();
  const minute = new Float32Array(16_000 * VOICE_PART_SECONDS).fill(0.1);
  for (let index = 0; index < VOICE_MAX_PARTS; index += 1) buffer.append(minute, 16_000, true);
  assert.equal(buffer.limitReached, true);
  const result = buffer.finish()!;
  assert.equal(result.parts.length, 16); assert.equal(result.durationMs, 960_000); assert.equal(result.limitReached, true);
  validateVoiceParts(result.parts);
  assert.throws(() => validateVoiceParts([...result.parts, result.parts[0]!]), /speech.recording_limit_invalid/);
  const empty = new VoicePcmBuffer();
  empty.append(new Float32Array(16_000 * 5), 16_000, false);
  assert.equal(empty.finish(), null);
});

test("manual and playback preemption wait for the previous microphone to close, stale leases cannot release a new owner", async () => {
  const ownership = new VoiceOwnership();
  const stopped = deferred<void>();
  const old = await ownership.acquire("wake", () => stopped.promise);
  let acquired = false;
  const manualPromise = ownership.acquire("manual", async () => undefined, true).then((lease) => { acquired = true; return lease; });
  await settle(); assert.equal(acquired, false);
  stopped.resolve(undefined); const manual = await manualPromise;
  await old.release(); assert.equal(ownership.getSnapshot().owner, "manual");
  await ownership.beginPlayback("tts");
  assert.equal(ownership.getSnapshot().owner, null); assert.equal(ownership.getSnapshot().playback, true);
  await assert.rejects(ownership.acquire("automatic", async () => undefined), /speech.playback_active/);
  ownership.endPlayback("tts"); await manual.release();
  await ownership.reset(); assert.deepEqual(ownership.getSnapshot(), { owner: null, playback: false });
});

test("manual voice is click start / click stop with send, and empty / cancel / unavailable never send", async () => {
  for (const outcome of ["voice", "empty", "cancel", "disabled", "failure"] as const) {
    let started = 0, stopped = 0, cancelled = 0, sent = 0;
    const states: ManualVoiceStatus[] = [];
    const ownership = new VoiceOwnership();
    const controller = new ManualVoiceController({ ownership, ready: async () => outcome !== "disabled",
      recorder: (progress) => ({ start: async () => { started += 1; if (outcome === "failure") throw new Error("speech.microphone_unavailable"); progress(1_000); },
        stop: async () => { stopped += 1; return outcome === "empty" ? null : recording(); }, cancel: async () => { cancelled += 1; } }),
      send: async () => { sent += 1; }, status: (state) => states.push(state) });
    await controller.toggle();
    if (outcome === "disabled" || outcome === "failure") {
      assert.equal(states.at(-1)?.phase, "idle"); assert.equal(sent, 0);
      assert.equal(started, outcome === "disabled" ? 0 : 1);
    } else {
      assert.equal(states.at(-1)?.phase, "recording"); assert.equal(sent, 0);
      if (outcome === "cancel") await controller.cancel(); else await controller.toggle();
      assert.equal(sent, outcome === "voice" ? 1 : 0);
      assert.equal(stopped, outcome === "cancel" ? 0 : 1);
      if (outcome === "cancel") assert.equal(cancelled, 1);
    }
    assert.equal(ownership.getSnapshot().owner, null);
  }
});

test("double click during readiness cancels the pending start instead of creating two microphones", async () => {
  const ready = deferred<boolean>(); let opened = 0;
  const controller = new ManualVoiceController({ ownership: new VoiceOwnership(), ready: () => ready.promise,
    recorder: () => { opened += 1; return { start: async () => undefined, stop: async () => null, cancel: async () => undefined }; },
    send: async () => assert.fail("cancelled start sent"), status: () => undefined });
  const first = controller.toggle(); await controller.toggle(); ready.resolve(true); await first;
  assert.equal(opened, 0);
});

test("a cancelled readiness reply cannot close or overwrite the next manual microphone", async () => {
  const ready = deferred<boolean>();
  const ownership = new VoiceOwnership();
  const states: ManualVoiceStatus[] = [];
  let checks = 0, cancelled = 0;
  const controller = new ManualVoiceController({ ownership, ready: () => ++checks === 1 ? ready.promise : Promise.resolve(true),
    recorder: () => ({ start: async () => undefined, stop: async () => null, cancel: async () => { cancelled += 1; } }),
    send: async () => assert.fail("cancelled capture sent"), status: (status) => states.push(status) });
  const stale = controller.toggle();
  await controller.cancel();
  await controller.toggle();
  ready.reject(new Error("speech.stt_unavailable"));
  await stale;
  assert.equal(ownership.getSnapshot().owner, "manual");
  assert.equal(states.at(-1)?.phase, "recording");
  assert.equal(cancelled, 0);
  await controller.cancel();
  assert.equal(cancelled, 1);
  assert.equal(ownership.getSnapshot().owner, null);
});

test("cancelling a queued lease never preempts the new active microphone", async () => {
  const ownership = new VoiceOwnership();
  const released = deferred<void>();
  const old = await ownership.acquire("wake", () => released.promise);
  let stopped = 0, shouldAcquire = true;
  const current = ownership.acquire("automatic", async () => { stopped += 1; }, true);
  const stale = ownership.acquire("seamless", async () => undefined, true, () => shouldAcquire);
  shouldAcquire = false;
  released.resolve();
  const lease = await current;
  await assert.rejects(stale, /speech.capture_cancelled/);
  assert.equal(stopped, 0);
  assert.equal(lease.isCurrent(), true);
  await old.release();
  await lease.release();
});

test("manual failed send retains the exact recording for explicit retry and discard never resends", async () => {
  let captures = 0, sends = 0; const values: VoiceRecording[] = []; const states: ManualVoiceStatus[] = [];
  const value = recording();
  const controller = new ManualVoiceController({ ownership: new VoiceOwnership(), ready: async () => true,
    recorder: () => ({ start: async () => { captures += 1; }, stop: async () => value, cancel: async () => undefined }),
    send: async (recording) => { sends += 1; values.push(recording); if (sends === 1) throw new Error("speech.voice_send_failed"); },
    status: (status) => states.push(status) });
  await controller.toggle(); await controller.toggle();
  assert.equal(states.at(-1)?.phase, "retained"); assert.equal(sends, 1);
  await controller.toggle(); assert.equal(sends, 2); assert.equal(captures, 1); assert.equal(values[0], values[1]);
  assert.equal(states.at(-1)?.phase, "idle");
  await controller.cancel(); assert.equal(sends, 2);
});

test("wake releases native KWS, plays the entire cue, then and only then starts STT capture", async () => {
  const cue = deferred<void>(); const calls: string[] = []; const statuses: AutomaticVoiceStatus[] = [];
  const ownership = new VoiceOwnership(); let controller!: AutomaticVoiceController;
  const ports: AutomaticVoicePorts = { ownership, ready: async () => true,
    wake: { start: async (keyword) => { calls.push(`wake:${keyword}`); return { session_id: "wake-test", phase: "woke", microphone_released: true, code: null }; },
      poll: async () => assert.fail("completed wake was polled"), stop: async () => { calls.push("release"); return { session_id: "wake-test", phase: "stopped", microphone_released: true, code: null }; } },
    cue: async () => { calls.push("cue-start"); await cue.promise; calls.push("cue-ended"); },
    capture: async () => { calls.push("capture"); return recording(); }, send: async () => { calls.push("send"); controller.configure(automaticVoiceDefaults, "更名北辰", false); },
    status: (status) => statuses.push(status), delay: async () => undefined };
  controller = new AutomaticVoiceController(ports);
  controller.configure({ ...automaticVoiceDefaults, enabled: true }, "更名北辰", false);
  await settle(); assert.deepEqual(calls, ["wake:更名北辰", "release", "cue-start"]);
  assert.equal(ownership.getSnapshot().owner, null);
  cue.resolve(undefined); await settle(); await controller.dispose();
  assert.deepEqual(calls, ["wake:更名北辰", "release", "cue-start", "cue-ended", "capture", "send"]);
  assert.ok(statuses.some((status) => status.phase === "cue"));
});

test("off while native start is pending releases the late grant without cue, capture or send", async () => {
  const start = deferred<import("../src/platform/voice-wake-runtime.js").WakeSnapshot>(); let stopped = 0;
  const ownership = new VoiceOwnership();
  const controller = new AutomaticVoiceController({ ownership, ready: async () => true,
    wake: { start: () => start.promise, poll: async () => assert.fail("off listener polled"), stop: async () => { stopped += 1; return { session_id: "late", phase: "stopped", microphone_released: true, code: null }; } },
    cue: async () => assert.fail("off listener played cue"), capture: async () => assert.fail("off listener captured"),
    send: async () => assert.fail("off listener sent"), status: () => undefined, delay: async () => undefined });
  controller.configure({ ...automaticVoiceDefaults, enabled: true }, "北辰", false); await settle();
  controller.configure(automaticVoiceDefaults, "北辰", false);
  start.resolve({ session_id: "late", phase: "listening", microphone_released: false, code: null });
  await controller.dispose(); assert.equal(stopped, 1); assert.equal(ownership.getSnapshot().owner, null);
});

test("wake completion waits for native exit notification and rechecks authoritative state without a JavaScript polling heartbeat", async () => {
  const nativeExit = deferred<import("../src/platform/voice-wake-runtime.js").WakeSnapshot>(); const calls: string[] = [];
  let controller!: AutomaticVoiceController;
  const released = { session_id: "wake-native", phase: "woke" as const, microphone_released: true, code: null };
  controller = new AutomaticVoiceController({ ownership: new VoiceOwnership(), ready: async () => true,
    wake: { start: async () => ({ ...released, phase: "listening", microphone_released: false }),
      wait: () => nativeExit.promise, poll: async () => { calls.push("native-state"); return released; },
      stop: async () => { calls.push("native-release"); return released; } },
    cue: async () => { calls.push("cue"); }, capture: async () => { calls.push("capture"); controller.configure(automaticVoiceDefaults, "北辰", false); return null; },
    send: async () => assert.fail("empty recording sent"), status: () => undefined,
    delay: async () => assert.fail("production event path used a timer heartbeat") });
  controller.configure({ ...automaticVoiceDefaults, enabled: true }, "北辰", false); await settle(); assert.deepEqual(calls, []);
  nativeExit.resolve(released); await settle(); await controller.dispose();
  assert.deepEqual(calls, ["native-state", "native-release", "cue", "capture"]);
});

test("native wake notification tolerates event-before-response ordering, ignores unreleased/foreign data, and cancels waiting", async () => {
  const events = new WakeEventSignal(); const session = `wake-${"a".repeat(32)}`;
  const snapshot = { session_id: session, phase: "woke" as const, microphone_released: true, code: null };
  events.receive({ ...snapshot, microphone_released: false }); events.receive({ ...snapshot, session_id: "bad" });
  const cancelled = new AbortController(); const waiting = events.wait(session, cancelled.signal);
  cancelled.abort(); await assert.rejects(waiting, /speech.capture_cancelled/);
  events.receive(snapshot);
  assert.deepEqual(await events.wait(session, new AbortController().signal), snapshot);
});

test("continuous capture skips KWS and cue, uses configured silence, pauses for own playback and cancels empty work", async () => {
  const closed = deferred<void>(); let captures = 0; let sent = 0;
  const ownership = new VoiceOwnership();
  const controller = new AutomaticVoiceController({ ownership, ready: async () => true,
    wake: { start: async () => assert.fail("continuous invoked KWS"), poll: async () => assert.fail("continuous polled KWS"), stop: async () => assert.fail("continuous stopped KWS") },
    cue: async () => assert.fail("continuous played wake cue"),
    capture: async (silenceMs, finishEmpty, signal) => {
      captures += 1; assert.equal(silenceMs, 7_000); assert.equal(finishEmpty, false);
      return new Promise((_, reject) => signal.addEventListener("abort", () => { void closed.promise.then(() => reject(new Error("speech.capture_cancelled"))); }, { once: true }));
    }, send: async () => { sent += 1; }, status: () => undefined, delay: async () => undefined });
  controller.configure({ ...automaticVoiceDefaults, enabled: true, mode: "continuous", silenceSeconds: 7 }, "北辰", false); await settle();
  let playbackGranted = false;
  const playback = ownership.beginPlayback("own-tts").then(() => { playbackGranted = true; });
  await settle(); assert.equal(playbackGranted, false);
  closed.resolve(undefined); await playback;
  controller.configure(automaticVoiceDefaults, "北辰", false); await controller.dispose();
  assert.equal(captures, 1); assert.equal(sent, 0); ownership.endPlayback("own-tts");
});

test("automatic STT prerequisite and default off never activate a microphone", async () => {
  const statuses: AutomaticVoiceStatus[] = []; let starts = 0;
  const controller = new AutomaticVoiceController({ ownership: new VoiceOwnership(), ready: async () => false,
    wake: { start: async () => { starts += 1; throw new Error("unexpected"); }, poll: async () => assert.fail(), stop: async () => assert.fail() },
    cue: async () => assert.fail(), capture: async () => assert.fail(), send: async () => assert.fail(),
    status: (status) => statuses.push(status), delay: async () => undefined });
  controller.configure(automaticVoiceDefaults, "北辰", false); await settle(); assert.equal(starts, 0);
  controller.configure({ ...automaticVoiceDefaults, enabled: true }, "北辰", false); await settle();
  assert.equal(starts, 0); assert.equal(statuses.at(-1)?.code, "speech.stt_unavailable");
  await controller.dispose();
});

test("a proven send failure retains the exact head through rerenders; explicit retry never makes a fresh recording the head", async () => {
  let captures = 0, sends = 0; const recordings: VoiceRecording[] = []; const statuses: AutomaticVoiceStatus[] = [];
  let controller!: AutomaticVoiceController;
  const enabled = { ...automaticVoiceDefaults, enabled: true, mode: "continuous" as const };
  controller = new AutomaticVoiceController({ ownership: new VoiceOwnership(), ready: async () => true,
    wake: { start: async () => assert.fail(), poll: async () => assert.fail(), stop: async () => assert.fail() }, cue: async () => assert.fail(),
    capture: async (_silence, _empty, signal) => {
      if (++captures === 1) return recording();
      return pendingVoiceCapture(signal).promise;
    },
    send: async (recording) => {
      sends += 1; recordings.push(recording);
      if (sends === 1) {
        controller.configure(enabled, "北辰", true);
        throw new Error("speech.voice_send_failed");
      }
      controller.configure(automaticVoiceDefaults, "北辰", false);
    }, status: (status) => statuses.push(status), delay: async () => undefined });
  controller.configure(enabled, "北辰", false); await nextTurn();
  const capturesAtFailure = captures;
  controller.configure(enabled, "北辰", false); await nextTurn();
  assert.equal(captures, capturesAtFailure); assert.equal(sends, 1); assert.equal(statuses.at(-1)?.phase, "failed");
  assert.equal(statuses.at(-1)?.recordingRetained, true);
  controller.retry(); await nextTurn(); await controller.dispose();
  assert.equal(sends, 2); assert.equal(recordings[0], recordings[1]);
});

const continuousPreferences = { ...automaticVoiceDefaults, enabled: true, mode: "continuous" as const };
const unusedWake = { start: async () => assert.fail("unexpected wake"), poll: async () => assert.fail("unexpected wake poll"),
  stop: async () => assert.fail("unexpected wake stop") };

function pendingVoiceCapture(signal: AbortSignal) {
  const task = deferred<VoiceRecording | null>();
  const cancel = () => task.reject(new Error("speech.capture_cancelled"));
  signal.addEventListener("abort", cancel, { once: true });
  if (signal.aborted) cancel();
  return { ...task, promise: task.promise.finally(() => signal.removeEventListener("abort", cancel)) };
}

function continuousFixture(send: AutomaticVoicePorts["send"], overrides: Partial<AutomaticVoicePorts> = {}) {
  const ownership = overrides.ownership ?? new VoiceOwnership();
  const opened: Array<{ finish: (value: VoiceRecording | null) => void; startSpeech: () => void }> = [];
  const statuses: AutomaticVoiceStatus[] = [];
  const controller = new AutomaticVoiceController({ ownership, ready: async () => true, wake: unusedWake,
    cue: async () => assert.fail("unexpected wake cue"),
    capture: (_silence, _empty, signal, progress, speechStart) => {
      const capture = pendingVoiceCapture(signal);
      opened.push({ finish: capture.resolve, startSpeech: () => { speechStart(); progress(200); } });
      return capture.promise;
    }, send, status: (status) => statuses.push(status), delay: async () => undefined, ...overrides });
  return { controller, ownership, opened, statuses };
}

test("continuous capture reopens while a prior clip sends, and only exact same-session playback at speech start marks a reply", async () => {
  const firstReceipt = deferred<void>();
  const ownership = new VoiceOwnership();
  const clips = [recording(), recording(), recording()];
  const sent: Array<[VoiceRecording, string | null]> = [];
  let readinessReads = 0;
  const fixture = continuousFixture(async (clip, submission) => {
    sent.push([clip, submission.interruptedPlaybackId]);
    if (clip === clips[0]) await firstReceipt.promise;
  }, { ownership, duplexGroup: "native:session-a", playingReplyId: () => ownership.playingId("native:session-a"),
    ready: async () => { readinessReads += 1; return true; } });
  fixture.controller.configure(continuousPreferences, "北辰", false);
  try {
    await nextTurn();
    fixture.opened[0]!.startSpeech();
    fixture.opened[0]!.finish(clips[0]!);
    await nextTurn();
    assert.equal(fixture.opened.length, 2);
    assert.deepEqual(sent, [[clips[0], null]]);
    await ownership.beginPlayback("native-reply-a", "native:session-a");
    assert.equal(ownership.getSnapshot().owner, "automatic");
    fixture.opened[1]!.startSpeech();
    fixture.opened[1]!.finish(clips[1]!);
    await nextTurn();
    assert.equal(fixture.opened.length, 3);
    ownership.endPlayback("native-reply-a");
    fixture.opened[2]!.startSpeech();
    fixture.opened[2]!.finish(clips[2]!);
    await nextTurn();
    assert.equal(fixture.opened.length, 4);
    assert.equal(readinessReads, 1);
    assert.equal(sent.length, 1);
    firstReceipt.resolve();
    await nextTurn();
    assert.deepEqual(sent, [[clips[0], null], [clips[1], "native-reply-a"], [clips[2], null]]);
  } finally { await fixture.controller.dispose(); }
});

test("only a confirmed non-admission can retry the FIFO head; an unknown response never replays", async () => {
  assert.equal(nativeVoiceAdmissionFailure("beichen.conversation_queue_full"), "deferred");
  assert.equal(nativeVoiceAdmissionFailure("beichen.conversation_session_closed"), "rejected");
  assert.equal(nativeVoiceAdmissionFailure("desktop.response_envelope_unavailable"), "unknown");
  assert.equal(nativeVoiceAdmissionFailure("ipc.invalid_response_envelope"), "unknown");
  const delay = deferred<void>();
  const first = recording();
  const second = recording();
  const sent: VoiceRecording[] = [];
  const fixture = continuousFixture(async (clip) => {
    sent.push(clip);
    if (sent.length === 1) throw new Error("speech.voice_send_deferred");
    if (sent.length === 2) throw new Error("speech.voice_send_unknown");
  }, { delay: () => delay.promise });
  fixture.controller.configure(continuousPreferences, "北辰", false);
  try {
    await nextTurn();
    fixture.opened[0]!.finish(first);
    await nextTurn();
    fixture.opened[1]!.finish(second);
    await nextTurn();
    assert.deepEqual(sent, [first]);
    delay.resolve();
    await nextTurn();
    fixture.controller.retry();
    await nextTurn();
    assert.deepEqual(sent, [first, first, second]);
    assert.ok(fixture.statuses.some((status) => status.code === "speech.voice_send_unknown" && !status.recordingRetained));
    assert.equal(fixture.statuses.at(-1)?.code, null);
  } finally { await fixture.controller.dispose(); }
});

test("native turn and interaction backpressure pauses dispatch, not recording or its in-progress successor", async () => {
  const first = recording(); const second = recording();
  const sent: VoiceRecording[] = [];
  const fixture = continuousFixture(async (clip) => { sent.push(clip); });
  fixture.controller.configure(continuousPreferences, "北辰", false, true);
  try {
    await nextTurn();
    fixture.opened[0]!.finish(first);
    await nextTurn();
    fixture.opened[1]!.finish(second);
    await nextTurn();
    assert.equal(fixture.opened.length, 3);
    assert.deepEqual(sent, []);
    fixture.controller.configure(continuousPreferences, "北辰", false, false);
    await nextTurn();
    assert.equal(fixture.opened.length, 3);
    assert.equal(fixture.ownership.getSnapshot().owner, "automatic");
    assert.deepEqual(sent, [first, second]);
  } finally { await fixture.controller.dispose(); }
});

test("a busy initial STT status check re-arms on the native turn's next idle state", async () => {
  let readinessReads = 0;
  const fixture = continuousFixture(async () => assert.fail("nothing recorded"), {
    ready: async () => {
      if (++readinessReads === 1) throw { code: "beichen.llm_role_status_unavailable" };
      return true;
    },
  });
  fixture.controller.configure(continuousPreferences, "北辰", false, true);
  try {
    await nextTurn();
    assert.equal(readinessReads, 1);
    assert.equal(fixture.opened.length, 0);
    assert.equal(fixture.statuses.at(-1)?.code, null);
    fixture.controller.configure(continuousPreferences, "北辰", false, false);
    await nextTurn();
    assert.equal(readinessReads, 2);
    assert.equal(fixture.opened.length, 1);
  } finally { await fixture.controller.dispose(); }
});

test("continuous backpressure keeps every completed clip; disposed scope never drains into a replacement", async () => {
  const receipt = deferred<void>();
  const queued: VoiceRecording[] = [];
  const sent: VoiceRecording[] = [];
  let sending: AbortSignal | undefined;
  const fixture = continuousFixture(async (clip, submission) => { sent.push(clip); sending = submission.signal; await receipt.promise; });
  fixture.controller.configure(continuousPreferences, "北辰", false);
  await nextTurn();
  for (let index = 0; index < MAX_QUEUED_VOICE_RECORDINGS; index += 1) {
    const clip = recording();
    queued.push(clip);
    fixture.opened[index]!.finish(clip);
    await nextTurn();
  }
  assert.equal(fixture.opened.length, MAX_QUEUED_VOICE_RECORDINGS);
  assert.equal(fixture.statuses.at(-1)?.code, "speech.voice_queue_full");
  assert.deepEqual(sent, [queued[0]]);
  await fixture.controller.dispose();
  assert.equal(sending?.aborted, true);
  assert.equal(fixture.ownership.getSnapshot().owner, null);
  const replacement = continuousFixture(async (clip) => { sent.push(clip); }, { ownership: fixture.ownership });
  const replacementClip = recording();
  replacement.controller.configure(continuousPreferences, "北辰", false);
  try {
    receipt.resolve();
    await nextTurn();
    replacement.opened[0]!.finish(replacementClip);
    await nextTurn();
    assert.deepEqual(sent, [queued[0], replacementClip]);
  } finally { await replacement.controller.dispose(); }
});

test("native autoplay follows pending order, marks only the first audio of the exact reply, and clears only stale playback errors", () => {
  const audio = (attachmentId: string): AiConversationAttachment => ({ attachmentId, transferId: attachmentId,
    displayName: `${attachmentId}.wav`, mediaKind: "audio", mimeType: "audio/wav", sizeBytes: 20, temporary: false, capabilities: [] });
  const ordinary = audio("ordinary"); const steer = audio("steer"); const continuation = audio("steer-tail"); const user = audio("user-audio");
  const state = { ...initialAiFloatingState, pendingAutoPlayAudioAttachmentIds: [ordinary.attachmentId, user.attachmentId, steer.attachmentId, continuation.attachmentId],
    messages: [
      { role: "assistant" as const, requestId: "request-steer", id: "assistant-a", blocks: [], attachments: [steer, continuation] },
      { role: "user" as const, requestId: "request-steer", id: "user-a", blocks: [], attachments: [user] },
      { role: "assistant" as const, requestId: "request-ordinary", id: "assistant-b", blocks: [], attachments: [ordinary] },
    ] };
  const targets = new Map([["request-steer", "exact-old-playback"]]);
  assert.deepEqual(pendingNativeVoiceReplies(state, targets), [{ attachment: ordinary },
    { attachment: steer, interruptPlaybackId: "exact-old-playback" }, { attachment: continuation }]);
  assert.deepEqual(pendingNativeVoiceReplies({ ...state, pendingAutoPlayAudioAttachmentIds: [continuation.attachmentId] }, targets),
    [{ attachment: continuation }]);
  assert.equal(aiFloatingReducer({ ...state, errorCode: "beichen.voice_playback_failed" }, { type: "ai.voice_playback_recovered" }).errorCode, null);
  assert.equal(aiFloatingReducer({ ...state, errorCode: "beichen.request_failed" }, { type: "ai.voice_playback_recovered" }).errorCode, "beichen.request_failed");
});

test("voice preference persistence is identity-scoped, defaults off, modes exclusive, invalid writes preserve state", () => {
  const values = new Map<string, string>();
  const storage = memoryStorage(values);
  const a = new AutomaticVoicePreferenceStore("person-a", storage);
  assert.equal(a.get().enabled, false); assert.equal(a.get().silenceSeconds, 5);
  a.set({ ...a.get(), enabled: true, mode: "continuous", silenceSeconds: 7 });
  assert.equal(new AutomaticVoicePreferenceStore("person-a", storage).get().mode, "continuous");
  assert.equal(new AutomaticVoicePreferenceStore("person-b", storage).get().enabled, false);
  assert.throws(() => a.set({ ...a.get(), wakeWord: "bad\0word" }), /speech.wake_word_invalid/);
  assert.equal(a.get().mode, "continuous");
  assert.equal(normalizeAutomaticVoicePreferences({ mode: ["wake_word", "continuous"] }).mode, "wake_word");
});

test("retired global seamless key cannot enable listening or pending reply playback", async () => {
  const legacyKey = "yichen.speech.preferences.v1";
  const legacyValue = JSON.stringify({ seamlessVoice: true });
  const values = new Map<string, string>([[legacyKey, legacyValue]]);
  const reads: string[] = [];
  const storage = memoryStorage(values, (key) => { reads.push(key); });
  const preferences = new AutomaticVoicePreferenceStore("retired-prototype-owner", storage).get();
  assert.equal(preferences.enabled, false);
  const ownership = new VoiceOwnership();
  const calls: string[] = [];
  const controller = new AutomaticVoiceController({ ownership, ready: async () => { calls.push("stt"); return false; },
    wake: { start: async () => assert.fail("legacy key started wake"), poll: async () => assert.fail(), stop: async () => assert.fail() },
    cue: async () => assert.fail("legacy key played cue"), capture: async () => assert.fail("legacy key started capture"),
    send: async () => assert.fail("legacy key sent voice"), status: () => undefined, delay: async () => assert.fail() });
  const player = new AutomaticVoiceReplyPlayer({ ownership, claims: new VoiceReplyClaims(),
    open: async (_: { attachmentId: string }) => assert.fail("legacy key opened reply"),
    release: async () => assert.fail(), play: async () => assert.fail("legacy key played reply"),
    consume: () => assert.fail("legacy key consumed reply"), failure: () => assert.fail() });
  controller.configure(preferences, "北辰", false);
  player.configure("retired-prototype-owner", preferences.enabled, { attachmentId: "pending-reply" });
  await settle();
  await controller.dispose(); await player.dispose();
  assert.deepEqual(calls, []);
  assert.deepEqual(ownership.getSnapshot(), { owner: null, playback: false });
  assert.deepEqual(reads, ["yichen.automatic-voice.v1:retired-prototype-owner"]);
  assert.equal(values.get(legacyKey), legacyValue);
});

test("multipart stage preserves order, validates all parts before I/O, and releases a staged prefix after failure", async () => {
  const part = recording().parts[0]!; const staged: number[] = []; const discarded: number[] = [];
  const emptyStaged: number[] = [];
  await assert.rejects(stageVoiceParts([part, { ...part, durationMs: 60_001 }], {
    stage: async () => { staged.push(1); return 1; }, discard: async () => undefined, isCurrent: () => true }), /speech.recording_limit_invalid/);
  assert.deepEqual(staged, emptyStaged);
  await assert.rejects(stageVoiceParts([part, part], { stage: async () => { staged.push(staged.length + 1); if (staged.length === 2) throw new Error("failed"); return staged.length; },
    discard: async (id) => { discarded.push(id); }, isCurrent: () => true }), /failed/);
  assert.deepEqual(discarded, [1]);
  const order = await stageVoiceParts([part, part], { stage: async () => staged.length++, discard: async () => undefined, isCurrent: () => true });
  assert.deepEqual(order, [2, 3]);
});

test("long custom cue playback completes only on ended, cancellation pauses it, generated ding is a real WAV", async () => {
  class AudioFixture extends EventTarget {
    duration = 600; played = 0; paused = 0;
    async play() { this.played += 1; }
    pause() { this.paused += 1; }
  }
  const audio = new AudioFixture(); const signal = new AbortController(); let complete = false;
  const playback = playAudioToEnd(audio as unknown as HTMLAudioElement, signal.signal).then(() => { complete = true; });
  await settle(); assert.equal(complete, false); assert.equal(audio.played, 1);
  audio.dispatchEvent(new Event("ended")); await playback; assert.equal(complete, true);
  const cancelled = new AudioFixture(); const abort = new AbortController();
  const pending = playAudioToEnd(cancelled as unknown as HTMLAudioElement, abort.signal);
  abort.abort(); await assert.rejects(pending, /speech.capture_cancelled/); assert.equal(cancelled.paused, 1);
  const ding = generatedDing(); assert.equal(new TextDecoder().decode(ding.subarray(0, 4)), "RIFF"); assert.ok(ding.length > 44);
});

test("detached reply playback owns the same microphone fence and does not replay across page, panel or mode rerenders", async () => {
  const ownership = new VoiceOwnership(); const microphoneClosed = deferred<void>(); const audioEnded = deferred<void>();
  await ownership.acquire("wake", () => microphoneClosed.promise);
  const calls: string[] = [];
  const attachment = { attachmentId: "reply-a" };
  const player = new AutomaticVoiceReplyPlayer({ ownership, claims: new VoiceReplyClaims(),
    open: async (attachment: { attachmentId: string }) => { calls.push(`open:${attachment.attachmentId}`); return "preview-a"; },
    release: async (preview) => { calls.push(`release:${preview}`); },
    play: async () => { calls.push("play"); await audioEnded.promise; },
    consume: (_, id) => { calls.push(`consume:${id}`); }, failure: () => assert.fail("valid reply failed") });
  player.configure("person-a", true, attachment); await settle(); assert.deepEqual(calls, ["open:reply-a"]);
  player.configure("person-a", true, { ...attachment });
  microphoneClosed.resolve(undefined); await settle(); assert.deepEqual(calls, ["open:reply-a", "play"]);
  assert.equal(ownership.getSnapshot().playback, true);
  audioEnded.resolve(undefined); await settle();
  player.configure("person-a", true, attachment); await settle(); await player.dispose();
  assert.deepEqual(calls, ["open:reply-a", "play", "release:preview-a", "consume:reply-a"]);
  assert.equal(ownership.getSnapshot().playback, false);
});

test("a late reply preview after off or identity handoff is released without audio or cross-identity consumption", async () => {
  const preview = deferred<string>(); const calls: string[] = []; let currentScope = "person-a";
  const player = new AutomaticVoiceReplyPlayer({ ownership: new VoiceOwnership(), claims: new VoiceReplyClaims(),
    open: async (attachment: { attachmentId: string }) => attachment.attachmentId === "old" ? preview.promise : "new-preview",
    release: async (id) => { calls.push(`release:${id}`); },
    play: async (id) => { calls.push(`play:${id}`); },
    consume: (scope, id) => { if (scope === currentScope) calls.push(`consume:${scope}:${id}`); }, failure: () => assert.fail() });
  player.configure("person-a", true, { attachmentId: "old" }); await settle();
  player.configure("person-a", false, null); currentScope = "person-b";
  player.configure("person-b", true, { attachmentId: "new" });
  preview.resolve("old-preview"); await settle(); await player.dispose();
  assert.deepEqual(calls, ["release:old-preview", "play:new-preview", "release:new-preview", "consume:person-b:new"]);
});

test("native replacement waits for its preview and interrupts only the targeted audible reply", async () => {
  const ownership = new VoiceOwnership();
  const opened = deferred<string>();
  const ended = deferred<void>();
  const regularStarted = deferred<void>();
  const events: string[] = [];
  const player = new AutomaticVoiceReplyPlayer({ ownership, claims: new VoiceReplyClaims(),
    open: async ({ attachmentId }: { attachmentId: string }) => {
      if (attachmentId === "bad") throw new Error("preview unavailable");
      if (attachmentId === "new") return opened.promise;
      return attachmentId;
    },
    release: async () => undefined,
    play: async (name: string, signal) => {
      events.push(name);
      if (name === "old") await new Promise<void>(resolve => signal.addEventListener("abort", () => { events.push("old aborted"); resolve(); }, { once: true }));
      if (name === "ordinary") { regularStarted.resolve(undefined); await ended.promise; }
    },
    consume: () => undefined, failure: () => { events.push("preview failed"); },
  });
  const options = { duplexGroup: "room" };
  player.configure("room", true, { attachmentId: "old" }, options);
  await settle();
  const target = ownership.playingId("room")!;
  assert(target);
  player.configure("room", true, { attachmentId: "ordinary" }, options);
  player.configure("room", true, { attachmentId: "bad" }, { ...options, interruptPlaybackId: target });
  await settle();
  assert.deepEqual(events, ["old", "preview failed"]);
  player.configure("room", true, { attachmentId: "new" }, { ...options, interruptPlaybackId: target });
  await settle();
  assert.deepEqual(events, ["old", "preview failed"]);
  opened.resolve("new");
  await regularStarted.promise;
  assert.deepEqual(events, ["old", "preview failed", "old aborted", "new", "ordinary"]);
  ended.resolve(undefined);
  await player.dispose();
});

test("shared reply claims prevent a remounted detached host from consuming the same generated audio twice", async () => {
  const claims = new VoiceReplyClaims(); const ended = deferred<void>(); let plays = 0;
  const ports = { ownership: new VoiceOwnership(), claims, open: async (_: { attachmentId: string }) => "preview",
    release: async () => undefined, play: async () => { plays += 1; await ended.promise; }, consume: () => undefined, failure: () => assert.fail() };
  const first = new AutomaticVoiceReplyPlayer(ports); const second = new AutomaticVoiceReplyPlayer(ports);
  first.configure("same-scope", true, { attachmentId: "reply" }); await settle();
  second.configure("same-scope", true, { attachmentId: "reply" }); await settle(); assert.equal(plays, 1);
  ended.resolve(undefined); await settle(); await first.dispose(); await second.dispose(); assert.equal(plays, 1);
});
