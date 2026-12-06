import { useEffect, useRef } from "react";
import type { ActivityContextEnvelope } from "../../../../.tmp/yichen-contracts/index.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { voiceWakeRuntime } from "../platform/voice-wake-runtime.js";
import { SeamlessVoiceRecorder } from "./audio-capture.js";
import { AutomaticVoiceController, automaticVoiceOff, throwIfAborted, voiceErrorCode } from "./automatic-voice-controller.js";
import { automaticVoicePreferences, useAutomaticVoicePreferences } from "./automatic-voice-preferences.js";
import { publishAutomaticVoiceStatus, registerAutomaticVoiceRetry } from "./automatic-voice-status.js";
import { voiceOwnership } from "./voice-ownership.js";
import { playWakeCue } from "./wake-cues.js";
import type { VoiceRecordingPart } from "./voice-buffer.js";
import type { ScopedVoiceSubmission } from "./voice-submission.js";

type VoiceSubmit = (wav: Uint8Array, durationMs: number, context: ActivityContextEnvelope, includePageInfo: boolean,
  parts?: ReadonlyArray<VoiceRecordingPart>, submission?: ScopedVoiceSubmission) => Promise<void>;

export function useAutomaticVoice(options: Readonly<{
  personId: string; identityScope: string; assistantName: string; paused: boolean; sendPaused: boolean;
  nativeSessionId: string | null; duplexGroup: string | undefined;
  playingReplyId: () => string | null;
  onInterruptedRequest: (requestId: string, playbackId: string) => void;
  activityContext: ActivityContextEnvelope; send: VoiceSubmit;
}>): void {
  const preferences = useAutomaticVoicePreferences(options.personId);
  const latest = useRef(options);
  latest.current = options;
  const controller = useRef<AutomaticVoiceController | null>(null);
  useEffect(() => {
    const sameScope = () => latest.current.identityScope === options.identityScope && latest.current.personId === options.personId;
    const runtime = new AutomaticVoiceController({
      ownership: voiceOwnership,
      ...(options.duplexGroup === undefined ? {} : { duplexGroup: options.duplexGroup }),
      playingReplyId: options.playingReplyId,
      ready: async () => { const status = await beichenRuntime.llmRoleStatus(); return status.roles.stt.enabled && status.roles.stt.availability === "ready"; },
      wake: voiceWakeRuntime,
      cue: (value, signal) => playWakeCue(options.personId, value, signal),
      capture: captureAutomaticUtterance,
      send: (recording, { signal, interruptedPlaybackId }) => {
        const isCurrent = () => sameScope() && !signal.aborted && !latest.current.paused && automaticVoicePreferences(options.personId).get().enabled;
        if (!isCurrent()) throw new Error("speech.capture_cancelled");
        const submission = options.nativeSessionId === null ? undefined : {
          sessionId: options.nativeSessionId,
          isCurrent,
          onRequest: (requestId: string) => {
            if (interruptedPlaybackId !== null && isCurrent()) latest.current.onInterruptedRequest(requestId, interruptedPlaybackId);
          },
        };
        return latest.current.send(recording.wav, recording.durationMs, latest.current.activityContext, false, recording.parts, submission);
      },
      status: (value) => { if (controller.current === runtime && sameScope()) publishAutomaticVoiceStatus(options.personId, value); },
      delay: (signal) => abortableDelay(400, signal),
    });
    controller.current = runtime;
    const unregister = registerAutomaticVoiceRetry(options.personId, () => runtime.retry());
    runtime.configure(preferences, latest.current.assistantName, latest.current.paused, latest.current.sendPaused);
    return () => {
      unregister();
      if (controller.current === runtime) {
        controller.current = null;
        publishAutomaticVoiceStatus(options.personId, automaticVoiceOff);
      }
      void runtime.dispose().catch((error: unknown) => {
        if (controller.current === null && sameScope()) publishAutomaticVoiceStatus(options.personId,
          { phase: "failed", code: voiceErrorCode(error), durationMs: 0, limitReached: false, recordingRetained: false });
      });
    };
    // The identity and native conversation own the queue; settings configure it below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [options.identityScope, options.personId]);
  useEffect(() => { controller.current?.configure(preferences, options.assistantName, options.paused, options.sendPaused); },
    [preferences, options.assistantName, options.paused, options.sendPaused]);
}

function captureAutomaticUtterance(silenceMs: number, finishEmpty: boolean, signal: AbortSignal, onProgress: (durationMs: number) => void,
  onSpeechStart: () => void) {
  return new Promise<import("./voice-buffer.js").VoiceRecording | null>((resolve, reject) => {
    let settled = false;
    const finish = (recording: import("./voice-buffer.js").VoiceRecording | null, error?: unknown) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", cancelled);
      if (error !== undefined) reject(error); else resolve(recording);
    };
    const recorder = new SeamlessVoiceRecorder({ onUtterance: (recording) => finish(recording), onEmpty: () => finish(null),
      onError: (error) => finish(null, error), onProgress, onSpeechStart }, silenceMs, finishEmpty);
    const cancelled = () => { void recorder.cancel().then(() => finish(null, new Error("speech.capture_cancelled")), (error: unknown) => finish(null, error)); };
    signal.addEventListener("abort", cancelled, { once: true });
    if (signal.aborted) { cancelled(); return; }
    void recorder.start().catch((error: unknown) => finish(null, error));
  });
}

function abortableDelay(durationMs: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    try { throwIfAborted(signal); } catch (error) { reject(error); return; }
    const cancelled = () => { clearTimeout(timer); reject(new Error("speech.capture_cancelled")); };
    const timer = setTimeout(() => { signal.removeEventListener("abort", cancelled); resolve(); }, durationMs);
    signal.addEventListener("abort", cancelled, { once: true });
  });
}
