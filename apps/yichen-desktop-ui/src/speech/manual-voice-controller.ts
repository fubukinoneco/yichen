import type { VoiceRecording } from "./voice-buffer.js";
import type { MicrophoneLease, VoiceOwnership } from "./voice-ownership.js";
import { voiceErrorCode } from "./automatic-voice-controller.js";

export type ManualVoiceStatus = Readonly<{ phase: "idle" | "starting" | "recording" | "sending" | "retained"; durationMs: number; code: string | null }>;
export interface ManualRecorder {
  start(): Promise<void>;
  stop(): Promise<VoiceRecording | null>;
  cancel(): Promise<void>;
}

export class ManualVoiceController {
  private recorder: ManualRecorder | null = null;
  private lease: MicrophoneLease | null = null;
  private phase: ManualVoiceStatus["phase"] = "idle";
  private epoch = 0;
  private durationMs = 0;
  private retained: VoiceRecording | null = null;
  private cancelling: Promise<void> | null = null;
  constructor(private readonly ports: Readonly<{
    ownership: VoiceOwnership; ready: () => Promise<boolean>;
    readyToSend?: () => Promise<boolean>;
    recorder: (progress: (durationMs: number) => void, limit: () => void) => ManualRecorder;
    send: (recording: VoiceRecording) => Promise<void>;
    status: (value: ManualVoiceStatus) => void;
  }>) {}

  async toggle(): Promise<void> {
    if (this.phase === "sending" || this.cancelling !== null) return;
    if (this.phase === "starting") { await this.cancel(); return; }
    if (this.phase === "recording") { await this.finish(); return; }
    if (this.phase === "retained") { await this.sendRetained(); return; }
    const epoch = ++this.epoch;
    this.durationMs = 0;
    this.publish("starting");
    let recorder: ManualRecorder | null = null;
    let lease: MicrophoneLease | null = null;
    try {
      if (!await this.ports.ready()) throw new Error("speech.stt_unavailable");
      if (epoch !== this.epoch) return;
      if (this.ports.ownership.getSnapshot().owner === "manual") throw new Error("speech.capture_already_active");
      const capture = this.ports.recorder((durationMs) => {
        if (epoch === this.epoch) { this.durationMs = durationMs; this.publish("recording"); }
      }, () => { if (epoch === this.epoch) void this.finish(); });
      this.recorder = recorder = capture;
      lease = await this.ports.ownership.acquire("manual", async () => {
        if (epoch === this.epoch) {
          this.epoch += 1;
          this.recorder = null;
          this.lease = null;
          this.publish("idle", "speech.recording_cancelled");
        }
        await capture.cancel();
      }, true, () => epoch === this.epoch);
      if (epoch !== this.epoch || !lease.isCurrent()) { await this.release(capture, lease); return; }
      this.lease = lease;
      await capture.start();
      if (epoch === this.epoch && lease.isCurrent()) this.publish("recording");
    } catch (error) {
      try { await this.release(recorder, lease); }
      finally {
        if (epoch === this.epoch) {
          this.recorder = null;
          this.lease = null;
          this.publish("idle", voiceErrorCode(error));
        }
      }
    }
  }

  async cancel(): Promise<void> {
    if (this.cancelling !== null) return this.cancelling;
    const epoch = ++this.epoch;
    this.retained = null;
    const recorder = this.recorder, lease = this.lease;
    this.recorder = null;
    this.lease = null;
    this.cancelling = this.release(recorder, lease);
    try { await this.cancelling; }
    finally {
      this.cancelling = null;
      if (epoch === this.epoch) this.publish("idle");
    }
  }

  private async finish(): Promise<void> {
    const recorder = this.recorder, lease = this.lease;
    if (recorder === null || this.phase === "sending") return;
    const epoch = this.epoch;
    this.publish("sending");
    try {
      const recording = await recorder.stop();
      await lease?.release();
      if (epoch !== this.epoch) return;
      this.recorder = null;
      this.lease = null;
      if (recording === null) { this.publish("idle", "speech.recording_empty"); return; }
      this.retained = recording;
      await this.sendRetained();
    } catch {
      try { await this.release(recorder, lease); }
      finally {
        if (epoch === this.epoch) {
          this.recorder = null;
          this.lease = null;
          this.publish("idle", "speech.voice_send_failed");
        }
      }
    }
  }

  private async sendRetained(): Promise<void> {
    const recording = this.retained;
    if (recording === null) return;
    const epoch = this.epoch;
    this.publish("sending");
    try {
      if (!await (this.ports.readyToSend ?? this.ports.ready)()) throw new Error("speech.stt_unavailable");
      if (epoch !== this.epoch) return;
      await this.ports.send(recording);
      if (epoch === this.epoch) {
        this.retained = null;
        this.publish("idle", recording.limitReached ? "speech.recording_limit_reached" : null);
      }
    } catch (error) {
      if (epoch !== this.epoch) return;
      const code = voiceErrorCode(error);
      if (code === "speech.voice_send_unknown") {
        this.retained = null;
        this.publish("idle", code);
      } else {
        this.publish("retained", code);
      }
    }
  }

  private async release(recorder: ManualRecorder | null, lease: MicrophoneLease | null): Promise<void> {
    try { await recorder?.cancel(); }
    finally { await lease?.release(); }
  }

  private publish(phase: ManualVoiceStatus["phase"], code: string | null = null): void {
    this.phase = phase;
    this.ports.status({ phase, code, durationMs: this.durationMs });
  }
}
