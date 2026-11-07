import type { AutomaticVoicePreferences } from "./automatic-voice-preferences.js";
import type { MicrophoneLease, VoiceOwnership } from "./voice-ownership.js";
import type { VoiceRecording } from "./voice-buffer.js";
import type { WakeSnapshot } from "../platform/voice-wake-runtime.js";

export type AutomaticVoiceStatus = Readonly<{
  phase: "off" | "waiting" | "wake_listening" | "cue" | "recording" | "sending" | "failed";
  code: string | null;
  durationMs: number;
  limitReached: boolean;
  recordingRetained: boolean;
}>;
export const automaticVoiceOff: AutomaticVoiceStatus = Object.freeze({ phase: "off", code: null, durationMs: 0, limitReached: false, recordingRetained: false });
export type AutomaticVoicePorts = Readonly<{
  ownership: VoiceOwnership;
  ready: () => Promise<boolean>;
  wake: Readonly<{
    start: (keyword: string, language: string) => Promise<WakeSnapshot>;
    poll: (sessionId: string) => Promise<WakeSnapshot>;
    stop: (sessionId: string) => Promise<WakeSnapshot>;
    wait?: (sessionId: string, signal: AbortSignal) => Promise<WakeSnapshot>;
  }>;
  cue: (preferences: AutomaticVoicePreferences, signal: AbortSignal) => Promise<void>;
  capture: (silenceMs: number, finishEmpty: boolean, signal: AbortSignal, progress: (durationMs: number) => void) => Promise<VoiceRecording | null>;
  send: (recording: VoiceRecording) => Promise<void>;
  status: (value: AutomaticVoiceStatus) => void;
  delay: (signal: AbortSignal) => Promise<void>;
}>;

/** Authenticated lifetime, independent of the settings and conversation views. */
export class AutomaticVoiceController {
  private preferences: AutomaticVoicePreferences | null = null;
  private assistantName = "北辰";
  private paused = true;
  private disposed = false;
  private active: AbortController | null = null;
  private running: Promise<void> | null = null;
  private failure: string | null = null;
  private retained: VoiceRecording | null = null;
  private notice: string | null = null;
  private revision = "";
  private unsubscribe: () => void;

  constructor(private readonly ports: AutomaticVoicePorts) {
    this.unsubscribe = ports.ownership.subscribe(() => this.reconcile());
  }

  configure(preferences: AutomaticVoicePreferences, assistantName: string, paused: boolean): void {
    const revision = JSON.stringify([preferences, assistantName, paused]);
    this.preferences = preferences;
    this.assistantName = assistantName.trim() || "北辰";
    this.paused = paused;
    if (!preferences.enabled) { this.retained = null; this.notice = null; }
    if (revision !== this.revision) {
      this.revision = revision;
      if (this.retained === null) this.failure = null;
      this.active?.abort();
    }
    this.reconcile();
  }

  retry(): void { this.failure = null; this.reconcile(); }

  async dispose(): Promise<void> {
    this.disposed = true;
    this.unsubscribe();
    this.active?.abort();
    await this.running;
    this.retained = null;
    this.ports.status(automaticVoiceOff);
  }

  private reconcile(): void {
    if (this.disposed) return;
    if (!this.preferences?.enabled) { this.active?.abort(); this.ports.status(automaticVoiceOff); return; }
    if (this.failure !== null) { this.publish("failed", this.failure); return; }
    if (this.paused) { this.active?.abort(); this.publish("waiting"); return; }
    if (this.running !== null) return;
    const ownership = this.ports.ownership.getSnapshot();
    if (ownership.owner !== null || ownership.playback) { this.publish("waiting"); return; }
    const active = new AbortController();
    this.active = active;
    const preferences = this.preferences;
    this.running = this.turn(preferences, active.signal)
      .catch((error: unknown) => {
        if (active.signal.aborted && this.retained === null) return;
        this.failure = voiceErrorCode(error);
        this.publish("failed", this.failure);
      })
      .finally(() => {
        if (this.active === active) this.active = null;
        this.running = null;
        this.reconcile();
      });
  }

  private async turn(preferences: AutomaticVoicePreferences, signal: AbortSignal): Promise<void> {
    let lease: MicrophoneLease | null = null;
    let wakeSession: string | null = null;
    let wakeStarting: Promise<WakeSnapshot> | null = null;
    let captureTask: Promise<VoiceRecording | null> | null = null;
    const releaseWake = async () => {
      if (wakeStarting !== null && wakeSession === null) {
        wakeSession = (await wakeStarting.catch(() => null))?.session_id ?? null;
      }
      if (wakeSession === null) return;
      const stopped = await this.ports.wake.stop(wakeSession);
      if (!stopped.microphone_released) throw new Error("speech.wake_release_failed");
      wakeSession = null;
    };
    try {
      this.publish("waiting");
      if (!await this.ports.ready()) throw new Error("speech.stt_unavailable");
      throwIfAborted(signal);
      if (this.retained !== null) {
        await this.sendRetained();
        return;
      }
      if (preferences.mode === "wake_word") {
        lease = await this.ports.ownership.acquire("wake", async () => {
          this.active?.abort();
          await releaseWake();
        });
        throwIfAborted(signal);
        wakeStarting = this.ports.wake.start(preferences.wakeWord || this.assistantName, preferences.language);
        const started = await wakeStarting;
        wakeStarting = null;
        wakeSession = started.session_id;
        throwIfAborted(signal);
        this.publish("wake_listening");
        let snapshot = started;
        if ((snapshot.phase === "starting" || snapshot.phase === "listening") && this.ports.wake.wait !== undefined) {
          await this.ports.wake.wait(wakeSession, signal);
          throwIfAborted(signal);
          snapshot = await this.ports.wake.poll(wakeSession);
          if (snapshot.phase === "starting" || snapshot.phase === "listening") throw new Error("speech.wake_event_invalid");
        }
        while (snapshot.phase === "starting" || snapshot.phase === "listening") {
          await this.ports.delay(signal);
          snapshot = await this.ports.wake.poll(wakeSession);
          throwIfAborted(signal);
        }
        if (snapshot.phase !== "woke" || !snapshot.microphone_released) {
          throw new Error(snapshot.code ?? "speech.wake_release_failed");
        }
        await releaseWake();
        await lease.release();
        lease = null;
        this.publish("cue");
        await this.ports.cue(preferences, signal);
        throwIfAborted(signal);
      }
      lease = await this.ports.ownership.acquire("automatic", async () => {
        this.active?.abort();
        await captureTask?.catch(() => undefined);
      });
      throwIfAborted(signal);
      this.notice = null;
      this.publish("recording");
      throwIfAborted(signal);
      captureTask = this.ports.capture(preferences.silenceSeconds * 1000, preferences.mode === "wake_word", signal,
        (durationMs) => { if (!signal.aborted) this.publish("recording", null, durationMs); });
      const recording = await captureTask;
      await lease.release();
      lease = null;
      throwIfAborted(signal);
      if (recording !== null) {
        this.retained = recording;
        if (recording.limitReached) this.notice = "speech.recording_limit_reached";
        await this.sendRetained();
      }
    } finally {
      await releaseWake();
      await lease?.release();
    }
  }

  private async sendRetained(): Promise<void> {
    const recording = this.retained;
    if (recording === null) return;
    this.publish("sending", null, recording.durationMs, recording.limitReached);
    await this.ports.send(recording);
    if (this.retained === recording) this.retained = null;
  }

  private publish(phase: AutomaticVoiceStatus["phase"], code: string | null = null, durationMs = 0, limitReached = false): void {
    this.ports.status({ phase, code: code ?? this.notice, durationMs, limitReached: limitReached || this.notice !== null, recordingRetained: this.retained !== null });
  }
}

export function voiceErrorCode(error: unknown): string {
  if (typeof error === "object" && error !== null && "code" in error && typeof error.code === "string") return error.code;
  return error instanceof Error && error.message.startsWith("speech.") ? error.message : "speech.capture_failed";
}

export function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("speech.capture_cancelled");
}
