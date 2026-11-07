import type { VoiceOwnership } from "./voice-ownership.js";
import { throwIfAborted } from "./automatic-voice-controller.js";

type ReplyClaim = Readonly<{ started: () => void; release: () => void }>;

export class VoiceReplyClaims {
  private active = new Map<string, { token: symbol; done: Promise<void> }>();
  private consumed = new Set<string>();

  async acquire(key: string, signal: AbortSignal): Promise<ReplyClaim | null> {
    while (this.active.has(key)) { await this.active.get(key)!.done; throwIfAborted(signal); }
    throwIfAborted(signal);
    if (this.consumed.has(key)) return null;
    const token = Symbol(key);
    let done!: () => void;
    this.active.set(key, { token, done: new Promise<void>((resolve) => { done = resolve; }) });
    return {
      started: () => {
        this.consumed.add(key);
        if (this.consumed.size > 256) this.consumed.delete(this.consumed.values().next().value!);
      },
      release: () => {
        if (this.active.get(key)?.token !== token) return;
        this.active.delete(key);
        done();
      },
    };
  }
}

export class AutomaticVoiceReplyPlayer<TAttachment extends { attachmentId: string }, TPreview> {
  private selected: { scope: string; attachment: TAttachment } | null = null;
  private active: AbortController | null = null;
  private running: Promise<void> | null = null;
  private completed = new Set<string>();
  private disposed = false;

  constructor(private readonly ports: Readonly<{
    ownership: VoiceOwnership; claims: VoiceReplyClaims;
    open: (attachment: TAttachment) => Promise<TPreview>;
    release: (preview: TPreview) => Promise<void>;
    play: (preview: TPreview, signal: AbortSignal) => Promise<void>;
    consume: (scope: string, attachmentId: string) => void;
    failure: (scope: string) => void;
  }>) {}

  configure(scope: string, enabled: boolean, attachment: TAttachment | null): void {
    const selected = enabled && attachment !== null ? { scope, attachment } : null;
    if (this.selected?.scope === selected?.scope && this.selected?.attachment.attachmentId === selected?.attachment.attachmentId) return;
    this.selected = selected;
    this.active?.abort();
    this.reconcile();
  }

  async dispose(): Promise<void> {
    this.disposed = true;
    this.selected = null;
    this.active?.abort();
    await this.running;
  }

  private reconcile(): void {
    if (this.disposed || this.running !== null || this.selected === null) return;
    const selected = this.selected;
    const key = JSON.stringify([selected.scope, selected.attachment.attachmentId]);
    if (this.completed.has(key)) return;
    const active = new AbortController();
    this.active = active;
    this.running = this.play(selected.scope, selected.attachment, key, active.signal).finally(() => {
      this.completed.add(key);
      if (this.active === active) this.active = null;
      this.running = null;
      this.reconcile();
    });
  }

  private async play(scope: string, attachment: TAttachment, key: string, signal: AbortSignal): Promise<void> {
    let claim: ReplyClaim | null = null;
    let preview: TPreview | null = null;
    let playback = false;
    const playbackId = `automatic-reply:${key}`;
    try {
      claim = await this.ports.claims.acquire(key, signal);
      if (claim === null) return;
      preview = await this.ports.open(attachment);
      throwIfAborted(signal);
      playback = true;
      await this.ports.ownership.beginPlayback(playbackId);
      throwIfAborted(signal);
      claim.started();
      await this.ports.play(preview, signal);
    } catch {
      if (!signal.aborted) this.ports.failure(scope);
    } finally {
      if (playback) this.ports.ownership.endPlayback(playbackId);
      if (preview !== null) await this.ports.release(preview).catch(() => undefined);
      claim?.release();
      this.ports.consume(scope, attachment.attachmentId);
    }
  }
}

export const voiceReplyClaims = new VoiceReplyClaims();
