import type { VoiceOwnership } from "./voice-ownership.js";
import { throwIfAborted } from "./automatic-voice-controller.js";
import { ConversationPlaybackQueue } from "./conversation-playback-queue.js";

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
  private scope: string | null = null;
  private enabled = false;
  private readonly queue = new ConversationPlaybackQueue();
  private readonly pending = new Set<string>();
  private readonly completed = new Set<string>();
  private readonly running = new Set<Promise<void>>();
  private generation = 0;
  private disposed = false;

  constructor(private readonly ports: Readonly<{
    ownership: VoiceOwnership; claims: VoiceReplyClaims;
    open: (attachment: TAttachment) => Promise<TPreview>;
    release: (preview: TPreview) => Promise<void>;
    play: (preview: TPreview, signal: AbortSignal) => Promise<void>;
    consume: (scope: string, attachmentId: string) => void;
    failure: (scope: string) => void;
    success?: (scope: string) => void;
  }>) {}

  configure(scope: string, enabled: boolean, attachment: TAttachment | null, options: Readonly<{
    duplexGroup?: string | undefined; interruptPlaybackId?: string | undefined;
  }> = {}): void {
    if (this.disposed) return;
    if (this.scope !== scope || this.enabled !== enabled) {
      this.generation += 1;
      this.queue.clear();
    }
    this.scope = scope;
    this.enabled = enabled;
    if (!enabled || attachment === null) return;
    const key = JSON.stringify([scope, attachment.attachmentId]);
    if (this.pending.has(key) || this.completed.has(key)) return;
    this.pending.add(key);
    const playbackId = `automatic-reply:${key}`;
    const generation = this.generation;
    const current = () => !this.disposed && this.generation === generation;
    const run = (async () => {
      let prepared: TPreview | null = null;
      try {
        if (options.interruptPlaybackId !== undefined) {
          // A failed replacement must not stop the reply the user interrupted.
          prepared = await this.ports.open(attachment);
          if (!current()) return;
        }
        await this.queue.enqueue((signal) => this.play(scope, attachment, key, playbackId, signal, options.duplexGroup, prepared),
          { key: playbackId, interruptKey: options.interruptPlaybackId });
      } catch {
        if (current()) this.ports.failure(scope);
      } finally {
        if (prepared !== null) await this.ports.release(prepared).catch(() => undefined);
      }
    })().finally(() => {
      this.pending.delete(key);
      this.completed.add(key);
      if (this.completed.size > 256) this.completed.delete(this.completed.values().next().value!);
      this.ports.consume(scope, attachment.attachmentId);
      this.running.delete(run);
    });
    this.running.add(run);
  }

  async dispose(): Promise<void> {
    this.disposed = true;
    this.scope = null;
    this.queue.clear();
    await Promise.allSettled(this.running);
  }

  private async play(scope: string, attachment: TAttachment, key: string, playbackId: string, signal: AbortSignal,
    duplexGroup: string | undefined, prepared: TPreview | null): Promise<void> {
    let claim: ReplyClaim | null = null;
    let preview: TPreview | null = null;
    let playback = false;
    try {
      claim = await this.ports.claims.acquire(key, signal);
      if (claim === null) return;
      preview = prepared ?? await this.ports.open(attachment);
      throwIfAborted(signal);
      playback = true;
      await this.ports.ownership.beginPlayback(playbackId, duplexGroup);
      throwIfAborted(signal);
      claim.started();
      await this.ports.play(preview, signal);
      if (!signal.aborted) this.ports.success?.(scope);
    } catch {
      if (!signal.aborted) this.ports.failure(scope);
    } finally {
      if (playback) this.ports.ownership.endPlayback(playbackId);
      if (preview !== null && prepared === null) await this.ports.release(preview).catch(() => undefined);
      claim?.release();
    }
  }
}

export const voiceReplyClaims = new VoiceReplyClaims();
