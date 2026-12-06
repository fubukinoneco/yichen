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
export const MAX_QUEUED_VOICE_RECORDINGS = 4;
export type AutomaticVoiceSubmission = Readonly<{
  signal: AbortSignal;
  interruptedPlaybackId: string | null;
}>;
export type AutomaticVoicePorts = Readonly<{
  ownership: VoiceOwnership;
  duplexGroup?: string;
  playingReplyId?: () => string | null;
  ready: () => Promise<boolean>;
  wake: Readonly<{
    start: (keyword: string, language: string) => Promise<WakeSnapshot>;
    poll: (sessionId: string) => Promise<WakeSnapshot>;
    stop: (sessionId: string) => Promise<WakeSnapshot>;
    wait?: (sessionId: string, signal: AbortSignal) => Promise<WakeSnapshot>;
  }>;
  cue: (preferences: AutomaticVoicePreferences, signal: AbortSignal) => Promise<void>;
  capture: (silenceMs: number, finishEmpty: boolean, signal: AbortSignal, progress: (durationMs: number) => void,
    speechStart: () => void) => Promise<VoiceRecording | null>;
  send: (recording: VoiceRecording, submission: AutomaticVoiceSubmission) => Promise<void>;
  status: (value: AutomaticVoiceStatus) => void;
  delay: (signal: AbortSignal) => Promise<void>;
}>;

type QueuedRecording = Readonly<{ recording: VoiceRecording; interruptedPlaybackId: string | null }>;
type CapturePhase = "waiting" | "wake_listening" | "cue" | "recording";

/** Authenticated lifetime, independent of the settings and conversation views. */
export class AutomaticVoiceController {
  private preferences: AutomaticVoicePreferences | null = null;
  private assistantName = "北辰";
  private paused = true;
  private sendPaused = true;
  private disposed = false;
  private active: AbortController | null = null;
  private running: Promise<void> | null = null;
  private sending: AbortController | null = null;
  private readonly queue: QueuedRecording[] = [];
  private captureFailure: string | null = null;
  private sendFailure: string | null = null;
  private notice: string | null = null;
  private capturePhase: CapturePhase = "waiting";
  private durationMs = 0;
  private continuousReady = false;
  private readinessDeferred = false;
  private revision = "";
  private unsubscribe: () => void;

  constructor(private readonly ports: AutomaticVoicePorts) {
    this.unsubscribe = ports.ownership.subscribe(() => this.reconcile());
  }

  configure(preferences: AutomaticVoicePreferences, assistantName: string, paused: boolean, sendPaused = paused): void {
    const revision = JSON.stringify([preferences, assistantName, paused]);
    this.preferences = preferences;
    this.assistantName = assistantName.trim() || "北辰";
    this.paused = paused;
    this.sendPaused = sendPaused;
    if (!sendPaused) this.readinessDeferred = false;
    if (!preferences.enabled) {
      this.sending?.abort();
      this.queue.length = 0;
      this.sendFailure = null;
      this.notice = null;
    }
    if (revision !== this.revision) {
      this.revision = revision;
      this.captureFailure = null;
      this.continuousReady = false;
      this.readinessDeferred = false;
      this.active?.abort();
    }
    this.reconcile();
  }

  retry(): void {
    this.captureFailure = null;
    this.sendFailure = null;
    this.readinessDeferred = false;
    this.reconcile();
  }

  async dispose(): Promise<void> {
    this.disposed = true;
    this.unsubscribe();
    this.active?.abort();
    this.sending?.abort();
    this.queue.length = 0;
    await this.running;
    this.ports.status(automaticVoiceOff);
  }

  private reconcile(): void {
    if (this.disposed) return;
    const preferences = this.preferences;
    if (!preferences?.enabled || this.paused) { this.publish(); return; }
    const group = preferences.mode === "continuous" ? this.ports.duplexGroup : undefined;
    const ownership = this.ports.ownership.getSnapshot();
    if (this.running === null && this.captureFailure === null && this.sendFailure === null && !this.readinessDeferred &&
      this.queue.length < (preferences.mode === "continuous" ? MAX_QUEUED_VOICE_RECORDINGS : 1) &&
      ownership.owner === null && (!ownership.playback || this.ports.ownership.canSharePlayback(group))) {
      const active = new AbortController();
      this.active = active;
      this.running = Promise.resolve().then(() => this.turn(preferences, active, group))
        .catch((error: unknown) => { if (!active.signal.aborted) this.captureFailure = voiceErrorCode(error); })
        .finally(() => {
          this.active = null;
          this.running = null;
          this.capturePhase = "waiting";
          this.durationMs = 0;
          this.reconcile();
        });
    }
    if (this.sending === null && !this.sendPaused && this.sendFailure === null && this.queue[0] !== undefined) {
      this.sendNext(this.queue[0]);
    }
    this.publish();
  }

  private async turn(preferences: AutomaticVoicePreferences, active: AbortController, group: string | undefined): Promise<void> {
    const { signal } = active;
    let lease: MicrophoneLease | null = null;
    let wakeSession: string | null = null;
    let wakeStarting: Promise<WakeSnapshot> | null = null;
    let captureTask: Promise<VoiceRecording | null> | null = null;
    let releasingWake: Promise<void> | null = null;
    const releaseWake = () => releasingWake ??= (async () => {
      if (wakeStarting !== null && wakeSession === null) {
        wakeSession = (await wakeStarting.catch(() => null))?.session_id ?? null;
      }
      if (wakeSession === null) return;
      const stopped = await this.ports.wake.stop(wakeSession);
      if (!stopped.microphone_released) throw new Error("speech.wake_release_failed");
      wakeSession = null;
    })();
    try {
      throwIfAborted(signal);
      if (preferences.mode !== "continuous" || !this.continuousReady) {
        let ready: boolean;
        try { ready = await this.ports.ready(); }
        catch (error) {
          const code = voiceErrorCode(error);
          if (!signal.aborted && preferences.mode === "continuous" && this.sendPaused &&
            (code === "beichen.llm_role_status_unavailable" || code === "beichen.llm_role_status_busy")) {
            this.readinessDeferred = true;
            return;
          }
          throw error;
        }
        if (!ready) throw new Error("speech.stt_unavailable");
        throwIfAborted(signal);
        if (preferences.mode === "continuous") this.continuousReady = true;
      }
      if (preferences.mode === "wake_word") {
        lease = await this.tryAcquire("wake", async () => {
          active.abort();
          await releaseWake();
        }, signal);
        if (lease === null) return;
        throwIfAborted(signal);
        wakeStarting = this.ports.wake.start(preferences.wakeWord || this.assistantName, preferences.language);
        const started = await wakeStarting;
        wakeStarting = null;
        wakeSession = started.session_id;
        throwIfAborted(signal);
        this.capturePhase = "wake_listening";
        this.publish();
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
        this.capturePhase = "cue";
        this.publish();
        await this.ports.cue(preferences, signal);
        throwIfAborted(signal);
      }
      lease = await this.tryAcquire("automatic", async () => {
        active.abort();
        await captureTask?.catch(() => undefined);
      }, signal, group);
      if (lease === null) return;
      throwIfAborted(signal);
      this.capturePhase = "recording";
      this.publish();
      throwIfAborted(signal);
      let interruptedPlaybackId: string | null = null;
      captureTask = this.ports.capture(preferences.silenceSeconds * 1000, preferences.mode === "wake_word", signal,
        (durationMs) => {
          if (signal.aborted) return;
          if (this.durationMs === 0 && durationMs > 0) this.notice = null;
          this.durationMs = durationMs;
          this.publish();
        }, () => {
          if (!signal.aborted && group !== undefined) interruptedPlaybackId = this.ports.playingReplyId?.() ?? null;
        });
      const recording = await captureTask;
      throwIfAborted(signal);
      if (recording !== null) {
        this.queue.push({ recording, interruptedPlaybackId });
        this.notice = recording.limitReached ? "speech.recording_limit_reached" : null;
      }
    } finally {
      try { await releaseWake(); }
      finally { await lease?.release(); }
    }
  }

  private async tryAcquire(kind: "wake" | "automatic", stop: () => Promise<void>, signal: AbortSignal, group?: string): Promise<MicrophoneLease | null> {
    try {
      return await this.ports.ownership.acquire(kind, stop, false, () => !signal.aborted, group);
    } catch (error) {
      const code = voiceErrorCode(error);
      if (code === "speech.capture_already_active" || code === "speech.playback_active") return null;
      throw error;
    }
  }

  private sendNext(next: QueuedRecording): void {
    const sending = new AbortController();
    const { signal } = sending;
    this.sending = sending;
    void Promise.resolve().then(async () => {
      throwIfAborted(signal);
      await this.ports.send(next.recording, { signal, interruptedPlaybackId: next.interruptedPlaybackId });
      if (this.queue[0] === next) this.queue.shift();
      if (!signal.aborted && this.notice !== "speech.recording_limit_reached") this.notice = null;
    }).catch(async (error: unknown) => {
      if (signal.aborted || this.queue[0] !== next) return;
      const code = voiceErrorCode(error);
      if (code === "speech.capture_cancelled" && this.paused) return;
      if (code === "speech.voice_send_deferred") {
        // A proven non-admission can wait without putting another clip ahead of it.
        await this.ports.delay(signal).catch(() => undefined);
      } else if (code === "speech.voice_send_unknown") {
        // No acceptance receipt is not proof of rejection. Never resend this clip.
        this.queue.shift();
        this.notice = code;
      } else {
        this.sendFailure = code;
      }
    }).finally(() => {
      this.sending = null;
      this.reconcile();
    });
  }

  private publish(): void {
    if (this.disposed) return;
    if (!this.preferences?.enabled) { this.ports.status(automaticVoiceOff); return; }
    const failure = this.sendFailure ?? this.captureFailure;
    const full = this.queue.length >= MAX_QUEUED_VOICE_RECORDINGS;
    const phase = this.paused ? "waiting" : failure !== null ? "failed" :
      this.capturePhase !== "waiting" ? this.capturePhase : this.sending === null ? "waiting" : "sending";
    this.ports.status({ phase, code: failure ?? (full ? "speech.voice_queue_full" : this.notice),
      durationMs: this.durationMs, limitReached: this.notice === "speech.recording_limit_reached",
      recordingRetained: this.sendFailure !== null && this.queue.length > 0 });
  }
}

export function voiceErrorCode(error: unknown): string {
  if (typeof error === "object" && error !== null && "code" in error && typeof error.code === "string") return error.code;
  return error instanceof Error && error.message.startsWith("speech.") ? error.message : "speech.capture_failed";
}

export function throwIfAborted(signal: AbortSignal): void {
  if (signal.aborted) throw new Error("speech.capture_cancelled");
}
