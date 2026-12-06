import { VoicePcmBuffer, voiceFrameIsSpeech, type VoiceRecording } from "./voice-buffer.js";
export { encodePcmWave, type VoiceRecording, type VoiceRecordingPart } from "./voice-buffer.js";

type CaptureListener = Readonly<{ onProgress?: ((durationMs: number) => void) | undefined; onLimit?: () => void }>;

export class VoiceRecorder {
  private stream: MediaStream | null = null;
  private context: AudioContext | null = null;
  private processor: ScriptProcessorNode | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private sink: GainNode | null = null;
  private buffer = new VoicePcmBuffer();
  private starting: Promise<void> | null = null;
  private generation = 0;

  constructor(private readonly listener: CaptureListener = {}) {}

  start(): Promise<void> {
    if (this.starting !== null || this.stream !== null) return Promise.reject(new Error("speech.capture_already_active"));
    this.buffer = new VoicePcmBuffer();
    const generation = ++this.generation;
    const starting = this.open(generation);
    this.starting = starting;
    return starting.finally(() => { if (this.starting === starting) this.starting = null; });
  }

  async stop(): Promise<VoiceRecording | null> {
    this.generation += 1;
    const buffer = this.buffer;
    this.buffer = new VoicePcmBuffer();
    await this.close();
    return buffer.finish();
  }

  async cancel(): Promise<void> {
    this.generation += 1;
    this.buffer = new VoicePcmBuffer();
    // A pending OS permission prompt cannot be cancelled. open() stops a late
    // stream by generation without holding the application microphone lease.
    await this.close();
  }

  protected accept(chunk: Float32Array, sampleRate: number): void {
    this.buffer.append(chunk, sampleRate, voiceFrameIsSpeech(chunk));
    this.listener.onProgress?.(this.buffer.durationMs);
    if (this.buffer.limitReached) this.listener.onLimit?.();
  }

  private async open(generation: number): Promise<void> {
    const stream = await requestSpeechStream();
    if (generation !== this.generation) { stream.getTracks().forEach((track) => track.stop()); return; }
    let context: AudioContext | null = null;
    try {
      context = new AudioContext({ latencyHint: "interactive" });
      const source = context.createMediaStreamSource(stream);
      const processor = context.createScriptProcessor(4096, 1, 1);
      const sink = context.createGain();
      sink.gain.value = 0;
      const sampleRate = context.sampleRate;
      processor.onaudioprocess = (event) => {
        if (generation === this.generation) this.accept(new Float32Array(event.inputBuffer.getChannelData(0)), sampleRate);
      };
      source.connect(processor);
      processor.connect(sink);
      sink.connect(context.destination);
      this.stream = stream;
      this.context = context;
      this.source = source;
      this.processor = processor;
      this.sink = sink;
    } catch (error) {
      stream.getTracks().forEach((track) => track.stop());
      await context?.close().catch(() => undefined);
      throw error;
    }
  }

  private async close(): Promise<void> {
    this.processor?.disconnect();
    this.source?.disconnect();
    this.sink?.disconnect();
    this.processor = null;
    this.source = null;
    this.sink = null;
    this.stream?.getTracks().forEach((track) => track.stop());
    this.stream = null;
    const context = this.context;
    this.context = null;
    if (context !== null && context.state !== "closed") await context.close().catch(() => undefined);
  }
}

// Source compatibility only; the conversation control no longer uses a hold gesture.
export { VoiceRecorder as PushToTalkRecorder };

export type SeamlessVoiceListener = Readonly<{
  onUtterance: (recording: VoiceRecording) => void;
  onError: (error: Error) => void;
  onSpeechStart?: () => void;
  onProgress?: (durationMs: number) => void;
  onEmpty?: () => void;
}>;

export class VoiceSilenceGate {
  private speakingMs = 0;
  private silenceMs = 0;
  private started = false;
  private waitingMs = 0;
  constructor(readonly silenceThresholdMs = 5_000, private readonly finishEmpty = false) {}

  accept(chunk: Float32Array, sampleRate: number): "waiting" | "speech" | "silence" | "finished" {
    const durationMs = chunk.length * 1000 / sampleRate;
    if (voiceFrameIsSpeech(chunk)) {
      this.speakingMs += durationMs;
      this.silenceMs = 0;
      this.started = this.speakingMs >= 180;
      return this.started ? "speech" : "waiting";
    }
    if (!this.started) {
      this.speakingMs = 0;
      this.waitingMs += durationMs;
      return this.finishEmpty && this.waitingMs >= this.silenceThresholdMs ? "finished" : "waiting";
    }
    this.silenceMs += durationMs;
    return this.silenceMs >= this.silenceThresholdMs ? "finished" : "silence";
  }
}

/** One utterance releases its microphone before entering STT. */
export class SeamlessVoiceRecorder extends VoiceRecorder {
  private gate: VoiceSilenceGate;
  private preRoll: Float32Array[] = [];
  private preRollSamples = 0;
  private hasSpeech = false;
  private finishing = false;
  private epoch = 0;
  constructor(private readonly callbacks: SeamlessVoiceListener, private readonly silenceMs = 5_000, private readonly finishEmpty = false) {
    super({ onProgress: callbacks.onProgress, onLimit: () => this.finishUtterance() });
    this.gate = new VoiceSilenceGate(silenceMs, finishEmpty);
  }

  override async start(): Promise<void> {
    const epoch = ++this.epoch;
    this.finishing = false;
    this.gate = new VoiceSilenceGate(this.silenceMs, this.finishEmpty);
    this.hasSpeech = false;
    this.preRoll = [];
    this.preRollSamples = 0;
    try { await super.start(); }
    catch (error) {
      if (epoch === this.epoch) this.callbacks.onError(error instanceof Error ? error : new Error("speech.capture_failed"));
      throw error;
    }
  }

  override async stop(): Promise<VoiceRecording | null> { await this.cancel(); return null; }

  override async cancel(): Promise<void> {
    this.epoch += 1;
    this.finishing = true;
    this.preRoll = [];
    this.preRollSamples = 0;
    await super.cancel();
  }

  protected override accept(chunk: Float32Array, sampleRate: number): void {
    if (this.finishing) return;
    const activity = this.gate.accept(chunk, sampleRate);
    if (!this.hasSpeech) {
      this.preRoll.push(chunk);
      this.preRollSamples += chunk.length;
      while (this.preRoll.length > 1 && this.preRollSamples > sampleRate * 0.5) this.preRollSamples -= this.preRoll.shift()?.length ?? 0;
      if (activity === "finished") { this.finishUtterance(); return; }
      if (activity !== "speech") return;
      this.hasSpeech = true;
      this.callbacks.onSpeechStart?.();
      for (const frame of this.preRoll) super.accept(frame, sampleRate);
      this.preRoll = [];
      return;
    }
    super.accept(chunk, sampleRate);
    if (activity === "finished") this.finishUtterance();
  }

  private finishUtterance(): void {
    if (this.finishing) return;
    this.finishing = true;
    const epoch = this.epoch;
    void super.stop().then((recording) => {
      if (epoch !== this.epoch) return;
      if (recording !== null) this.callbacks.onUtterance(recording);
      else this.callbacks.onEmpty?.();
    }).catch((error: unknown) => {
      if (epoch === this.epoch) this.callbacks.onError(error instanceof Error ? error : new Error("speech.capture_failed"));
    });
  }
}

export async function requestMicrophonePermission(): Promise<void> {
  const stream = await requestSpeechStream();
  stream.getTracks().forEach((track) => track.stop());
}

async function requestSpeechStream(): Promise<MediaStream> {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error("speech.microphone_unavailable");
  return navigator.mediaDevices.getUserMedia({
    audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true }, video: false,
  });
}
