type Playback = {
  key?: string | undefined;
  play: (signal: AbortSignal) => Promise<void>;
  resolve: () => void;
  reject: (error: unknown) => void;
};

/** One conversation's audio, ordered by audio readiness, not by render updates. */
export class ConversationPlaybackQueue {
  private readonly pending: Playback[] = [];
  private active: { controller: AbortController; done: Promise<void>; key?: string | undefined } | null = null;

  enqueue(play: Playback["play"], options: Readonly<{ key?: string | undefined; interruptKey?: string | undefined; interrupt?: boolean | undefined }> = {}): Promise<void> {
    const target = options.interruptKey;
    const preempt = target !== undefined && this.active?.key === target;
    if (preempt) {
      this.active?.controller.abort();
      for (let i = this.pending.length - 1; i >= 0; i -= 1) {
        if (this.pending[i]?.key === target) this.pending.splice(i, 1)[0]?.resolve();
      }
    } else if (options.interrupt && target === undefined) this.clear();
    return new Promise<void>((resolve, reject) => {
      const item = { key: options.key, play, resolve, reject };
      if (preempt) this.pending.unshift(item);
      else this.pending.push(item);
      this.drain();
    });
  }

  clear(): void {
    this.active?.controller.abort();
    for (const item of this.pending.splice(0)) item.resolve();
  }

  async idle(): Promise<void> {
    while (this.active !== null) await this.active.done;
  }

  private drain(): void {
    if (this.active !== null) return;
    const item = this.pending.shift();
    if (item === undefined) return;
    const controller = new AbortController();
    const done = Promise.resolve().then(async () => {
      if (!controller.signal.aborted) await item.play(controller.signal);
    }).then(item.resolve, (error: unknown) => {
      if (controller.signal.aborted) item.resolve();
      else item.reject(error);
    }).finally(() => {
      this.active = null;
      this.drain();
    });
    this.active = { controller, done, key: item.key };
  }
}
