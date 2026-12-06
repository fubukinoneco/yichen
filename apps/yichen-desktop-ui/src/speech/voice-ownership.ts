export type MicrophoneOwner = "manual" | "wake" | "automatic" | "seamless";
export type VoiceOwnershipSnapshot = Readonly<{ owner: MicrophoneOwner | null; playback: boolean }>;
export type MicrophoneLease = Readonly<{ release: () => Promise<void>; isCurrent: () => boolean }>;

export class VoiceOwnership {
  private owner: { kind: MicrophoneOwner; token: symbol; stop: () => Promise<void>; group?: string | undefined } | null = null;
  private playback = new Map<string, string | undefined>();
  private subscribers = new Set<() => void>();
  private queue: Promise<unknown> = Promise.resolve();
  private snapshot: VoiceOwnershipSnapshot = { owner: null, playback: false };

  getSnapshot = (): VoiceOwnershipSnapshot => this.snapshot;
  subscribe = (listener: () => void): (() => void) => {
    this.subscribers.add(listener);
    return () => this.subscribers.delete(listener);
  };

  canSharePlayback(group?: string): boolean {
    return this.playback.size === 0 || (group !== undefined && [...this.playback.values()].every((entry) => entry === group));
  }

  isPlaying(group: string): boolean {
    return this.playingId(group) !== null;
  }

  playingId(group: string): string | null {
    return [...this.playback].find(([, ownerGroup]) => ownerGroup === group)?.[0] ?? null;
  }

  acquire(kind: MicrophoneOwner, stop: () => Promise<void>, preempt = false, canAcquire?: () => boolean, duplexGroup?: string): Promise<MicrophoneLease> {
    return this.serialize(async () => {
      if (canAcquire?.() === false) throw new Error("speech.capture_cancelled");
      if (!this.canSharePlayback(duplexGroup)) throw new Error("speech.playback_active");
      if (this.owner !== null && !preempt) throw new Error("speech.capture_already_active");
      await this.stopOwner();
      if (canAcquire?.() === false) throw new Error("speech.capture_cancelled");
      if (!this.canSharePlayback(duplexGroup)) throw new Error("speech.playback_active");
      const token = Symbol(kind);
      this.owner = { kind, token, stop, group: duplexGroup };
      this.publish();
      return {
        isCurrent: () => this.owner?.token === token,
        release: () => this.serialize(async () => {
          if (this.owner?.token !== token) return;
          this.owner = null;
          this.publish();
        }),
      };
    });
  }

  beginPlayback(id: string, duplexGroup?: string): Promise<void> {
    this.playback.set(id, duplexGroup);
    this.publish();
    return this.serialize(async () => {
      if (this.playback.has(id) && (duplexGroup === undefined || this.owner?.group !== duplexGroup)) await this.stopOwner();
    });
  }

  endPlayback(id: string): void {
    if (this.playback.delete(id)) this.publish();
  }

  async reset(): Promise<void> {
    await this.serialize(() => this.stopOwner());
    this.playback.clear();
    this.publish();
  }

  private async stopOwner(): Promise<void> {
    const owner = this.owner;
    if (owner === null) return;
    await owner.stop();
    if (this.owner === owner) this.owner = null;
    this.publish();
  }

  private serialize<T>(operation: () => Promise<T>): Promise<T> {
    const result = this.queue.then(operation, operation);
    this.queue = result.catch(() => undefined);
    return result;
  }

  private publish(): void {
    this.snapshot = { owner: this.owner?.kind ?? null, playback: this.playback.size > 0 };
    for (const listener of this.subscribers) listener();
  }
}

export const voiceOwnership = new VoiceOwnership();
