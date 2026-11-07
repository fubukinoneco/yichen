import { useEffect, useRef } from "react";
import type { ActivityContextEnvelope } from "../../../../.tmp/yichen-contracts/index.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { voiceWakeRuntime } from "../platform/voice-wake-runtime.js";
import { SeamlessVoiceRecorder } from "./audio-capture.js";
import { AutomaticVoiceController, throwIfAborted, voiceErrorCode } from "./automatic-voice-controller.js";
import { useAutomaticVoicePreferences } from "./automatic-voice-preferences.js";
import { publishAutomaticVoiceStatus, registerAutomaticVoiceRetry } from "./automatic-voice-status.js";
import { voiceOwnership } from "./voice-ownership.js";
import { playWakeCue } from "./wake-cues.js";
import type { VoiceRecordingPart } from "./voice-buffer.js";

type VoiceSubmit = (wav: Uint8Array, durationMs: number, context: ActivityContextEnvelope, includePageInfo: boolean,
  parts?: ReadonlyArray<VoiceRecordingPart>) => Promise<void>;

export function useAutomaticVoice(options: Readonly<{
  personId: string; identityScope: string; assistantName: string; paused: boolean;
  activityContext: ActivityContextEnvelope; send: VoiceSubmit;
}>): void {
  const preferences = useAutomaticVoicePreferences(options.personId);
  const latest = useRef(options);
  latest.current = options;
  const controller = useRef<AutomaticVoiceController | null>(null);
  useEffect(() => {
    const runtime = new AutomaticVoiceController({
      ownership: voiceOwnership,
      ready: async () => { const status = await beichenRuntime.llmRoleStatus(); return status.roles.stt.enabled && status.roles.stt.availability === "ready"; },
      wake: voiceWakeRuntime,
      cue: (value, signal) => playWakeCue(options.personId, value, signal),
      capture: captureAutomaticUtterance,
      send: (recording) => {
        if (latest.current.identityScope !== options.identityScope || latest.current.personId !== options.personId) {
          throw new Error("speech.capture_cancelled");
        }
        return latest.current.send(recording.wav, recording.durationMs, latest.current.activityContext, false, recording.parts);
      },
      status: (value) => publishAutomaticVoiceStatus(options.personId, value),
      delay: (signal) => abortableDelay(400, signal),
    });
    controller.current = runtime;
    const unregister = registerAutomaticVoiceRetry(options.personId, () => runtime.retry());
    runtime.configure(preferences, latest.current.assistantName, latest.current.paused);
    return () => {
      unregister();
      if (controller.current === runtime) controller.current = null;
      const releaseFailed = (error: unknown) => publishAutomaticVoiceStatus(options.personId,
        { phase: "failed", code: voiceErrorCode(error), durationMs: 0, limitReached: false, recordingRetained: false });
      void runtime.dispose().catch(releaseFailed);
      void voiceOwnership.reset().catch(releaseFailed);
    };
    // The identity lifetime owns the device; settings changes configure it below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [options.identityScope, options.personId]);
  useEffect(() => { controller.current?.configure(preferences, options.assistantName, options.paused); },
    [preferences, options.assistantName, options.paused]);
}

function captureAutomaticUtterance(silenceMs: number, finishEmpty: boolean, signal: AbortSignal, onProgress: (durationMs: number) => void) {
  return new Promise<import("./voice-buffer.js").VoiceRecording | null>((resolve, reject) => {
    let settled = false;
    const finish = (recording: import("./voice-buffer.js").VoiceRecording | null, error?: unknown) => {
      if (settled) return;
      settled = true;
      signal.removeEventListener("abort", cancelled);
      if (error !== undefined) reject(error); else resolve(recording);
    };
    const recorder = new SeamlessVoiceRecorder({ onUtterance: (recording) => finish(recording), onEmpty: () => finish(null),
      onError: (error) => finish(null, error), onProgress }, silenceMs, finishEmpty);
    const cancelled = () => { void recorder.cancel().then(() => finish(null, new Error("speech.capture_cancelled"))); };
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
