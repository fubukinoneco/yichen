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
  constructor(private readonly ports: Readonly<{
    ownership: VoiceOwnership; ready: () => Promise<boolean>;
    recorder: (progress: (durationMs: number) => void, limit: () => void) => ManualRecorder;
    send: (recording: VoiceRecording) => Promise<void>;
    status: (value: ManualVoiceStatus) => void;
  }>) {}

  async toggle(): Promise<void> {
    if (this.phase === "sending") return;
    if (this.phase === "starting") { await this.cancel(); return; }
    if (this.phase === "recording") { await this.finish(); return; }
    if (this.phase === "retained") { await this.sendRetained(); return; }
    const epoch = ++this.epoch;
    this.durationMs = 0;
    this.publish("starting");
    try {
      if (!await this.ports.ready()) throw new Error("speech.stt_unavailable");
      if (epoch !== this.epoch) return;
      if (this.ports.ownership.getSnapshot().owner === "manual") throw new Error("speech.capture_already_active");
      const recorder = this.ports.recorder((durationMs) => {
        if (epoch === this.epoch) { this.durationMs = durationMs; this.publish("recording"); }
      }, () => { if (epoch === this.epoch) void this.finish(); });
      this.recorder = recorder;
      this.lease = await this.ports.ownership.acquire("manual", async () => {
        this.epoch += 1;
        await recorder.cancel();
        this.recorder = null;
        this.publish("idle", "speech.recording_cancelled");
      }, true);
      if (epoch !== this.epoch) { await recorder.cancel(); await this.lease.release(); this.lease = null; return; }
      await recorder.start();
      if (epoch === this.epoch) this.publish("recording");
    } catch (error) {
      await this.recorder?.cancel();
      await this.lease?.release();
      this.recorder = null;
      this.lease = null;
      if (epoch === this.epoch) this.publish("idle", voiceErrorCode(error));
    }
  }

  async cancel(): Promise<void> {
    this.epoch += 1;
    this.retained = null;
    const recorder = this.recorder;
    this.recorder = null;
    await recorder?.cancel();
    await this.lease?.release();
    this.lease = null;
    this.publish("idle");
  }

  private async finish(): Promise<void> {
    const recorder = this.recorder;
    if (recorder === null || this.phase === "sending") return;
    const epoch = this.epoch;
    this.recorder = null;
    this.publish("sending");
    try {
      const recording = await recorder.stop();
      await this.lease?.release();
      this.lease = null;
      if (epoch !== this.epoch) return;
      if (recording === null) { this.publish("idle", "speech.recording_empty"); return; }
      this.retained = recording;
      await this.sendRetained();
    } catch {
      await recorder.cancel();
      await this.lease?.release();
      this.lease = null;
      if (epoch === this.epoch) this.publish("idle", "speech.voice_send_failed");
    }
  }

  private async sendRetained(): Promise<void> {
    const recording = this.retained;
    if (recording === null) return;
    const epoch = this.epoch;
    this.publish("sending");
    try {
      if (!await this.ports.ready()) throw new Error("speech.stt_unavailable");
      if (epoch !== this.epoch) return;
      await this.ports.send(recording);
      if (epoch === this.epoch) {
        this.retained = null;
        this.publish("idle", recording.limitReached ? "speech.recording_limit_reached" : null);
      }
    } catch (error) {
      if (epoch === this.epoch) this.publish("retained", voiceErrorCode(error));
    }
  }

  private publish(phase: ManualVoiceStatus["phase"], code: string | null = null): void {
    this.phase = phase;
    this.ports.status({ phase, code, durationMs: this.durationMs });
  }
}
