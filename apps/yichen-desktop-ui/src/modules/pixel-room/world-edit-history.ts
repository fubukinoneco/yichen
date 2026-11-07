import type { World } from "./world-model.js";

/** Only immutable edit snapshots for this open view; never an activity log. */
export class WorldEditHistory {
  readonly #limit: number;
  #undo: World[] = [];
  #redo: World[] = [];

  constructor(limit = 20) {
    this.#limit = limit;
  }
  get canUndo(): boolean {
    return this.#undo.length > 0;
  }
  get canRedo(): boolean {
    return this.#redo.length > 0;
  }
  push(previous: World): void {
    this.#undo.push(previous);
    if (this.#undo.length > this.#limit) this.#undo.shift();
    this.#redo = [];
  }
  undo(current: World): World | null {
    const previous = this.#undo.pop();
    if (previous === undefined) return null;
    this.#redo.push(current);
    return { ...previous, revision: current.revision };
  }
  redo(current: World): World | null {
    const next = this.#redo.pop();
    if (next === undefined) return null;
    this.#undo.push(current);
    return { ...next, revision: current.revision };
  }
  clear(): void {
    this.#undo = [];
    this.#redo = [];
  }
}
