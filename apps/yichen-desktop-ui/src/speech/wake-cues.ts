import { voiceWakeRuntime } from "../platform/voice-wake-runtime.js";
import { encodePcmWave } from "./voice-buffer.js";
import type { AutomaticVoicePreferences } from "./automatic-voice-preferences.js";
import { voiceOwnership } from "./voice-ownership.js";

const CUSTOM_CUE_MAX_BYTES = 32 * 1024 * 1024;
const cueCache = new Map<string, Blob>();

export function generatedDing(): Uint8Array {
  const rate = 16_000;
  const pcm = new Float32Array(rate * 0.7);
  for (let index = 0; index < pcm.length; index += 1) {
    const time = index / rate;
    pcm[index] = (Math.sin(2 * Math.PI * 880 * time) + 0.3 * Math.sin(2 * Math.PI * 1320 * time)) *
      0.18 * Math.min(1, time / 0.01) * Math.exp(-time * 8);
  }
  return encodePcmWave([pcm], rate, rate, 1);
}

export async function importWakeCue(personId: string, file: File): Promise<string> {
  if (file.size === 0 || file.size > CUSTOM_CUE_MAX_BYTES ||
      (!file.type.startsWith("audio/") && !/\.(wav|mp3|ogg|m4a|aac|flac|opus)$/i.test(file.name))) {
    throw new Error("speech.cue_file_invalid");
  }
  const id = crypto.randomUUID();
  const database = await cueDatabase();
  try {
    await new Promise<void>((resolve, reject) => {
      const transaction = database.transaction("cues", "readwrite");
      transaction.objectStore("cues").put(file, `${personId}:${id}`);
      transaction.oncomplete = () => resolve();
      transaction.onerror = () => reject(new Error("speech.cue_store_failed"));
      transaction.onabort = () => reject(new Error("speech.cue_store_failed"));
    });
  } finally { database.close(); }
  return id;
}

export async function wakeCueBlob(personId: string, preferences: AutomaticVoicePreferences): Promise<Blob> {
  if (preferences.cue === "custom") {
    if (preferences.customCueId === null) throw new Error("speech.cue_unavailable");
    const database = await cueDatabase();
    try {
      return await new Promise<Blob>((resolve, reject) => {
        const request = database.transaction("cues", "readonly").objectStore("cues").get(`${personId}:${preferences.customCueId}`);
        request.onsuccess = () => request.result instanceof Blob ? resolve(request.result) : reject(new Error("speech.cue_unavailable"));
        request.onerror = () => reject(new Error("speech.cue_unavailable"));
      });
    } finally { database.close(); }
  }
  const cached = cueCache.get(preferences.cue);
  if (cached !== undefined) return cached;
  let bytes: Uint8Array;
  if (preferences.cue === "ding") bytes = generatedDing();
  else {
    const generated = await voiceWakeRuntime.cue(preferences.cue);
    if (generated.provenance !== "local_system_voice_not_redistributed") throw new Error("speech.cue_output_invalid");
    bytes = Uint8Array.from(atob(generated.wav_base64), (character) => character.charCodeAt(0));
  }
  const blob = new Blob([bytes as Uint8Array<ArrayBuffer>], { type: "audio/wav" });
  cueCache.set(preferences.cue, blob);
  return blob;
}

export async function playWakeCue(personId: string, preferences: AutomaticVoicePreferences, signal: AbortSignal): Promise<void> {
  const blob = await wakeCueBlob(personId, preferences);
  if (signal.aborted) throw new Error("speech.capture_cancelled");
  const key = `wake-cue:${crypto.randomUUID()}`;
  let url: string | null = null;
  try {
    await voiceOwnership.beginPlayback(key);
    if (signal.aborted) throw new Error("speech.capture_cancelled");
    url = URL.createObjectURL(blob);
    await playAudioToEnd(new Audio(url), signal);
  } finally { if (url !== null) URL.revokeObjectURL(url); voiceOwnership.endPlayback(key); }
}

export function playAudioToEnd(audio: HTMLAudioElement, signal: AbortSignal): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    let settled = false;
    const finish = (error?: Error) => {
      if (settled) return;
      settled = true;
      audio.removeEventListener("ended", ended);
      audio.removeEventListener("error", failed);
      signal.removeEventListener("abort", cancelled);
      audio.pause();
      if (error !== undefined) reject(error); else resolve();
    };
    const ended = () => finish();
    const failed = () => finish(new Error("speech.cue_playback_failed"));
    const cancelled = () => finish(new Error("speech.capture_cancelled"));
    audio.addEventListener("ended", ended, { once: true });
    audio.addEventListener("error", failed, { once: true });
    signal.addEventListener("abort", cancelled, { once: true });
    if (signal.aborted) { cancelled(); return; }
    void audio.play().catch(failed);
  });
}

function cueDatabase(): Promise<IDBDatabase> {
  if (typeof indexedDB === "undefined") return Promise.reject(new Error("speech.cue_store_unavailable"));
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("yichen.automatic-voice.cues.v1", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("cues");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(new Error("speech.cue_store_unavailable"));
    request.onblocked = () => reject(new Error("speech.cue_store_unavailable"));
  });
}
