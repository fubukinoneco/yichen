import { invokeDesktopCommand } from "./ipc-client.js";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type WakeProbe = Readonly<{ available: boolean; platform: string; languages: ReadonlyArray<string>; code: string | null }>;
export type WakeSnapshot = Readonly<{ session_id: string; phase: "starting" | "listening" | "woke" | "stopped" | "failed"; microphone_released: boolean; code: string | null }>;

export class WakeEventSignal {
  private latest = new Map<string, WakeSnapshot>();
  private waiters = new Set<(snapshot: WakeSnapshot) => void>();

  receive(value: unknown): void {
    if (typeof value !== "object" || value === null) return;
    const snapshot = value as Partial<WakeSnapshot>;
    if (typeof snapshot.session_id !== "string" || !/^wake-[a-f0-9]{32}$/.test(snapshot.session_id) || snapshot.microphone_released !== true ||
        !["woke", "stopped", "failed"].includes(snapshot.phase ?? "") || (snapshot.code !== null && typeof snapshot.code !== "string")) return;
    this.latest.set(snapshot.session_id, snapshot as WakeSnapshot);
    if (this.latest.size > 4) this.latest.delete(this.latest.keys().next().value!);
    for (const listener of this.waiters) listener(snapshot as WakeSnapshot);
  }

  wait(sessionId: string, signal: AbortSignal): Promise<WakeSnapshot> {
    if (signal.aborted) return Promise.reject(new Error("speech.capture_cancelled"));
    const ready = this.latest.get(sessionId);
    if (ready !== undefined) return Promise.resolve(ready);
    return new Promise((resolve, reject) => {
      const receive = (snapshot: WakeSnapshot) => {
        if (snapshot.session_id !== sessionId) return;
        cleanup(); resolve(snapshot);
      };
      const cancelled = () => { cleanup(); reject(new Error("speech.capture_cancelled")); };
      const cleanup = () => { this.waiters.delete(receive); signal.removeEventListener("abort", cancelled); };
      this.waiters.add(receive);
      signal.addEventListener("abort", cancelled, { once: true });
    });
  }
}

const events = new Map<string, { signal: WakeEventSignal; unlisten: UnlistenFn }>();

export const voiceWakeRuntime = {
  probe(): Promise<WakeProbe> { return invokeDesktopCommand("speech_wake_probe", "speech.wake.probe", {}); },
  async start(keyword: string, language: string): Promise<WakeSnapshot> {
    const signal = new WakeEventSignal();
    const unlisten = await listen<unknown>("yichen://voice-wake-closed", (event) => signal.receive(event.payload))
      .catch(() => { throw new Error("speech.wake_event_unavailable"); });
    try {
      const snapshot: WakeSnapshot = await invokeDesktopCommand("speech_wake_start", "speech.wake.start", { keyword, language, enabled: true });
      events.set(snapshot.session_id, { signal, unlisten });
      return snapshot;
    } catch (error) { unlisten(); throw error; }
  },
  wait(sessionId: string, signal: AbortSignal): Promise<WakeSnapshot> {
    const registered = events.get(sessionId);
    return registered === undefined ? Promise.reject(new Error("speech.wake_event_unavailable")) : registered.signal.wait(sessionId, signal);
  },
  poll(sessionId: string): Promise<WakeSnapshot> {
    return invokeDesktopCommand("speech_wake_poll", "speech.wake.poll", { session_id: sessionId });
  },
  async stop(sessionId: string): Promise<WakeSnapshot> {
    try { return await invokeDesktopCommand("speech_wake_stop", "speech.wake.stop", { session_id: sessionId }); }
    finally { events.get(sessionId)?.unlisten(); events.delete(sessionId); }
  },
  cue(cue: "here" | "please"): Promise<Readonly<{ wav_base64: string; provenance: string }>> {
    return invokeDesktopCommand("speech_wake_cue_generate", "speech.wake.cue_generate", { cue });
  },
};
