export const VOICE_SAMPLE_RATE = 16_000;
export const VOICE_PART_SECONDS = 60;
export const VOICE_MAX_PARTS = 16;
export const VOICE_MAX_SECONDS = VOICE_PART_SECONDS * VOICE_MAX_PARTS;
export const VOICE_MAX_PART_BYTES = 2 * 1024 * 1024;
export const VOICE_MAX_TOTAL_BYTES = 256 * 1024 * 1024;

export type VoiceRecordingPart = Readonly<{ wav: Uint8Array; durationMs: number }>;
export type VoiceRecording = VoiceRecordingPart & Readonly<{
  parts: ReadonlyArray<VoiceRecordingPart>;
  limitReached: boolean;
}>;

/** Keeps every attachment within the existing bounded voice ingress. */
export class VoicePcmBuffer {
  private samples: Float32Array[] = [];
  private sampleCount = 0;
  private totalSamples = 0;
  private speechSamples = 0;
  private parts: VoiceRecordingPart[] = [];
  private limited = false;
  private resampler = new StreamingPcmResampler();

  get durationMs(): number { return Math.round(this.totalSamples * 1000 / VOICE_SAMPLE_RATE); }
  get limitReached(): boolean { return this.limited; }

  append(chunk: Float32Array, sourceRate: number, speech: boolean): void {
    if (this.limited || chunk.length === 0) return;
    const pcm = this.resampler.push(chunk, sourceRate);
    const capacity = VOICE_MAX_SECONDS * VOICE_SAMPLE_RATE - this.totalSamples;
    let offset = 0;
    const accepted = Math.min(pcm.length, capacity);
    while (offset < accepted) {
      const length = Math.min(accepted - offset, VOICE_PART_SECONDS * VOICE_SAMPLE_RATE - this.sampleCount);
      this.samples.push(pcm.slice(offset, offset + length));
      this.sampleCount += length;
      this.totalSamples += length;
      if (speech) this.speechSamples += length;
      offset += length;
      if (this.sampleCount === VOICE_PART_SECONDS * VOICE_SAMPLE_RATE) this.flush();
    }
    this.limited = this.totalSamples === VOICE_MAX_SECONDS * VOICE_SAMPLE_RATE;
  }

  finish(): VoiceRecording | null {
    this.flush();
    const first = this.parts[0];
    if (first === undefined || this.speechSamples < VOICE_SAMPLE_RATE * 0.18) return null;
    return { wav: first.wav, durationMs: this.durationMs, parts: [...this.parts], limitReached: this.limited };
  }

  private flush(): void {
    if (this.sampleCount === 0) return;
    const durationMs = Math.round(this.sampleCount * 1000 / VOICE_SAMPLE_RATE);
    const wav = encodePcmWave(this.samples, VOICE_SAMPLE_RATE, VOICE_SAMPLE_RATE, VOICE_PART_SECONDS);
    if (wav.byteLength > VOICE_MAX_PART_BYTES) throw new Error("speech.recording_limit_invalid");
    this.parts.push({ wav, durationMs });
    this.samples = [];
    this.sampleCount = 0;
  }
}

class StreamingPcmResampler {
  private rate: number | null = null;
  private sourceSamples = 0;
  private targetSamples = 0;
  private previous: Float32Array<ArrayBuffer> = new Float32Array();

  push(chunk: Float32Array<ArrayBufferLike>, rate: number): Float32Array<ArrayBuffer> {
    if (!Number.isFinite(rate) || rate <= 0 || (this.rate !== null && this.rate !== rate)) throw new Error("speech.sample_rate_invalid");
    this.rate = rate;
    const end = this.sourceSamples + chunk.length;
    const targetEnd = Math.floor(end * VOICE_SAMPLE_RATE / rate);
    const result = new Float32Array(targetEnd - this.targetSamples);
    for (let index = 0; index < result.length; index += 1) {
      const sourceIndex = Math.floor((this.targetSamples + index) * rate / VOICE_SAMPLE_RATE) - this.sourceSamples;
      result[index] = sourceIndex >= 0 ? chunk[sourceIndex] ?? 0 : this.previous[this.previous.length + sourceIndex] ?? 0;
    }
    this.sourceSamples = end;
    this.targetSamples = targetEnd;
    // Carry owns its samples; incoming frames may be reused or shared views.
    this.previous = new Float32Array(chunk);
    return result;
  }
}

export function voiceFrameIsSpeech(chunk: Float32Array): boolean {
  if (chunk.length === 0) return false;
  let energy = 0;
  for (const sample of chunk) energy += sample * sample;
  return Math.sqrt(energy / chunk.length) >= 0.018;
}

export function validateVoiceParts(parts: ReadonlyArray<VoiceRecordingPart>): void {
  if (parts.length === 0 || parts.length > VOICE_MAX_PARTS) throw new Error("speech.recording_limit_invalid");
  let totalBytes = 0;
  for (const part of parts) {
    if (!Number.isSafeInteger(part.durationMs) || part.durationMs <= 0 || part.durationMs > VOICE_PART_SECONDS * 1000 ||
        part.wav.byteLength <= 44 || part.wav.byteLength > VOICE_MAX_PART_BYTES) throw new Error("speech.recording_limit_invalid");
    totalBytes += part.wav.byteLength;
  }
  if (totalBytes > VOICE_MAX_TOTAL_BYTES) throw new Error("speech.recording_limit_invalid");
}

export function encodePcmWave(chunks: ReadonlyArray<Float32Array>, sourceRate: number, targetRate = VOICE_SAMPLE_RATE, maxSeconds = VOICE_PART_SECONDS): Uint8Array {
  const source = new Float32Array(chunks.reduce((sum, chunk) => sum + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) { source.set(chunk, offset); offset += chunk.length; }
  const pcm = resamplePcm(source, sourceRate, targetRate);
  const length = Math.min(pcm.length, targetRate * maxSeconds);
  const buffer = new ArrayBuffer(44 + length * 2);
  const view = new DataView(buffer);
  writeAscii(view, 0, "RIFF");
  view.setUint32(4, 36 + length * 2, true);
  writeAscii(view, 8, "WAVE");
  writeAscii(view, 12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, targetRate, true);
  view.setUint32(28, targetRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeAscii(view, 36, "data");
  view.setUint32(40, length * 2, true);
  for (let index = 0; index < length; index += 1) {
    const sample = Math.max(-1, Math.min(1, pcm[index] ?? 0));
    view.setInt16(44 + index * 2, sample < 0 ? sample * 32768 : sample * 32767, true);
  }
  return new Uint8Array(buffer);
}

function resamplePcm(source: Float32Array, sourceRate: number, targetRate: number): Float32Array {
  if (!Number.isFinite(sourceRate) || sourceRate <= 0) throw new Error("speech.sample_rate_invalid");
  if (sourceRate === targetRate) return source;
  const result = new Float32Array(Math.floor(source.length * targetRate / sourceRate));
  for (let index = 0; index < result.length; index += 1) result[index] = source[Math.min(source.length - 1, Math.floor(index * sourceRate / targetRate))] ?? 0;
  return result;
}

function writeAscii(view: DataView, offset: number, value: string): void {
  for (let index = 0; index < value.length; index += 1) view.setUint8(offset + index, value.charCodeAt(index));
}
