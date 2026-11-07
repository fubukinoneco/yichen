import { useSyncExternalStore } from "react";

export type AutomaticVoiceMode = "wake_word" | "continuous";
export type WakeCue = "here" | "please" | "ding" | "custom";
export type AutomaticVoicePreferences = Readonly<{
  enabled: boolean;
  mode: AutomaticVoiceMode;
  wakeWord: string;
  language: "zh-CN" | "en-US" | "ja-JP";
  silenceSeconds: number;
  cue: WakeCue;
  customCueId: string | null;
  customCueName: string | null;
}>;

export const automaticVoiceDefaults: AutomaticVoicePreferences = Object.freeze({
  enabled: false, mode: "wake_word", wakeWord: "", language: "zh-CN", silenceSeconds: 5,
  cue: "here", customCueId: null, customCueName: null,
});

export function normalizeAutomaticVoicePreferences(value: unknown): AutomaticVoicePreferences {
  const record = typeof value === "object" && value !== null ? value as Record<string, unknown> : {};
  const wakeWord = typeof record.wakeWord === "string" ? record.wakeWord.trim() : "";
  if (wakeWord.length > 64 || /[\u0000-\u001f\u007f]/.test(wakeWord)) throw new Error("speech.wake_word_invalid");
  const silenceSeconds = typeof record.silenceSeconds === "number" && Number.isFinite(record.silenceSeconds)
    ? Math.max(1, Math.min(60, Math.round(record.silenceSeconds))) : 5;
  return Object.freeze({
    enabled: record.enabled === true, mode: record.mode === "continuous" ? "continuous" : "wake_word", wakeWord,
    language: record.language === "en-US" || record.language === "ja-JP" ? record.language : "zh-CN",
    silenceSeconds, cue: record.cue === "please" || record.cue === "ding" || record.cue === "custom" ? record.cue : "here",
    customCueId: typeof record.customCueId === "string" && /^[a-f0-9-]{36}$/.test(record.customCueId) ? record.customCueId : null,
    customCueName: typeof record.customCueName === "string" ? record.customCueName.slice(0, 180) : null,
  });
}

export class AutomaticVoicePreferenceStore {
  readonly key: string;
  private current: AutomaticVoicePreferences;
  private subscribers = new Set<() => void>();

  constructor(readonly personId: string, private readonly storage: Storage | null = availableStorage()) {
    if (!personId.trim()) throw new Error("speech.identity_unavailable");
    this.key = `yichen.automatic-voice.v1:${encodeURIComponent(personId)}`;
    try { this.current = normalizeAutomaticVoicePreferences(JSON.parse(storage?.getItem(this.key) ?? "null")); }
    catch { this.current = automaticVoiceDefaults; }
  }

  get = (): AutomaticVoicePreferences => this.current;
  set = (value: AutomaticVoicePreferences): void => {
    const normalized = normalizeAutomaticVoicePreferences(value);
    if (this.storage === null) throw new Error("speech.preferences_unavailable");
    try { this.storage.setItem(this.key, JSON.stringify(normalized)); }
    catch { throw new Error("speech.preferences_unavailable"); }
    this.current = normalized;
    for (const listener of this.subscribers) listener();
  };
  subscribe = (listener: () => void): (() => void) => {
    this.subscribers.add(listener);
    const changed = (event: StorageEvent) => {
      if (event.key !== this.key) return;
      try { this.current = normalizeAutomaticVoicePreferences(JSON.parse(event.newValue ?? "null")); }
      catch { this.current = automaticVoiceDefaults; }
      listener();
    };
    globalThis.addEventListener?.("storage", changed);
    return () => { this.subscribers.delete(listener); globalThis.removeEventListener?.("storage", changed); };
  };
}

function availableStorage(): Storage | null {
  try { return globalThis.localStorage ?? null; } catch { return null; }
}

const stores = new Map<string, AutomaticVoicePreferenceStore>();
export function automaticVoicePreferences(personId: string): AutomaticVoicePreferenceStore {
  let store = stores.get(personId);
  if (store === undefined) { store = new AutomaticVoicePreferenceStore(personId); stores.set(personId, store); }
  return store;
}

export function useAutomaticVoicePreferences(personId: string): AutomaticVoicePreferences {
  const store = automaticVoicePreferences(personId);
  return useSyncExternalStore(store.subscribe, store.get, () => automaticVoiceDefaults);
}
