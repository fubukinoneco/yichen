import { useSyncExternalStore } from "react";
import { automaticVoiceOff, type AutomaticVoiceStatus } from "./automatic-voice-controller.js";

const statuses = new Map<string, AutomaticVoiceStatus>();
const listeners = new Set<() => void>();
const retryListeners = new Map<string, () => void>();

export function publishAutomaticVoiceStatus(personId: string, status: AutomaticVoiceStatus): void {
  statuses.set(personId, status);
  for (const listener of listeners) listener();
}
export function automaticVoiceStatus(personId: string): AutomaticVoiceStatus { return statuses.get(personId) ?? automaticVoiceOff; }
export function registerAutomaticVoiceRetry(personId: string, retry: () => void): () => void {
  retryListeners.set(personId, retry);
  return () => { if (retryListeners.get(personId) === retry) retryListeners.delete(personId); };
}
export function retryAutomaticVoice(personId: string): void { retryListeners.get(personId)?.(); }
export function useAutomaticVoiceStatus(personId: string): AutomaticVoiceStatus {
  return useSyncExternalStore((listener) => { listeners.add(listener); return () => listeners.delete(listener); },
    () => automaticVoiceStatus(personId), () => automaticVoiceOff);
}
