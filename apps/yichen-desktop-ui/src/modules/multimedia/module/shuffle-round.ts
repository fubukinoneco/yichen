/** Finite shuffle/history semantics adapted from the original multimedia QueueModel. */
export class ShuffleRound {
  private remaining: Set<string>;
  private history: string[];
  private cursor: number;

  constructor(ids: ReadonlyArray<string>, currentId: string | null, private readonly random: () => number) {
    this.remaining = new Set(ids.filter(id => id !== currentId));
    this.history = currentId !== null && ids.includes(currentId) ? [currentId] : [];
    this.cursor = this.history.length - 1;
  }

  candidates(direction: -1 | 1): string[] {
    if (direction === -1) return this.history.slice(0, this.cursor).reverse();
    const result = this.history.slice(this.cursor + 1);
    const bag = [...this.remaining];
    while (bag.length) {
      let sample: number;
      try { sample = this.random(); } catch { throw new Error("随机播放未能生成有效顺序"); }
      if (!Number.isFinite(sample) || sample < 0 || sample >= 1) throw new Error("随机播放未能生成有效顺序");
      result.push(bag.splice(Math.floor(sample * bag.length), 1)[0]!);
    }
    return result;
  }

  attempted(id: string): void { this.remaining.delete(id); }

  clone(): ShuffleRound {
    const copy = new ShuffleRound([], null, this.random);
    copy.remaining = new Set(this.remaining);
    copy.history = [...this.history];
    copy.cursor = this.cursor;
    return copy;
  }

  accepted(id: string): void {
    this.remaining.delete(id);
    const previous = this.history.indexOf(id);
    if (previous >= 0) { this.cursor = previous; return; }
    this.history.splice(this.cursor + 1);
    this.history.push(id);
    this.cursor = this.history.length - 1;
  }

  remove(id: string): void {
    this.remaining.delete(id);
    const prefix = this.history.slice(0, this.cursor + 1).filter(entry => entry !== id);
    this.history = [...prefix, ...this.history.slice(this.cursor + 1).filter(entry => entry !== id)];
    this.cursor = prefix.length - 1;
  }
}
