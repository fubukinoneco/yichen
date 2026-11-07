export type MicrophoneOwner = "manual" | "wake" | "automatic" | "seamless";
export type VoiceOwnershipSnapshot = Readonly<{ owner: MicrophoneOwner | null; playback: boolean }>;
export type MicrophoneLease = Readonly<{ release: () => Promise<void>; isCurrent: () => boolean }>;

export class VoiceOwnership {
  private owner: { kind: MicrophoneOwner; token: symbol; stop: () => Promise<void> } | null = null;
  private playback = new Set<string>();
  private subscribers = new Set<() => void>();
  private queue: Promise<unknown> = Promise.resolve();
  private snapshot: VoiceOwnershipSnapshot = { owner: null, playback: false };

  getSnapshot = (): VoiceOwnershipSnapshot => this.snapshot;
  subscribe = (listener: () => void): (() => void) => {
    this.subscribers.add(listener);
    return () => this.subscribers.delete(listener);
  };

  acquire(kind: MicrophoneOwner, stop: () => Promise<void>, preempt = false): Promise<MicrophoneLease> {
    return this.serialize(async () => {
      if (this.playback.size > 0) throw new Error("speech.playback_active");
      if (this.owner !== null && !preempt) throw new Error("speech.capture_already_active");
      await this.stopOwner();
      if (this.playback.size > 0) throw new Error("speech.playback_active");
      const token = Symbol(kind);
      this.owner = { kind, token, stop };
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

  beginPlayback(id: string): Promise<void> {
    this.playback.add(id);
    this.publish();
    return this.serialize(() => this.stopOwner());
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
