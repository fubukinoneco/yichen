export type ComponentBindingCompensation = Readonly<{
  bindingId: string;
  expectedRevision: number;
}>;

const MAX_PENDING_BINDING_COMPENSATIONS = 128;

export class ComponentBindingCompensationQueue {
  readonly #pending = new Map<string, ComponentBindingCompensation>();

  get size(): number {
    return this.#pending.size;
  }

  values(): ReadonlyArray<ComponentBindingCompensation> {
    return [...this.#pending.values()];
  }

  async release(
    compensation: ComponentBindingCompensation,
    release: (bindingId: string, expectedRevision: number) => Promise<unknown>,
  ): Promise<boolean> {
    try {
      await release(compensation.bindingId, compensation.expectedRevision);
      this.#pending.delete(compensation.bindingId);
      return true;
    } catch {
      this.#pending.set(compensation.bindingId, compensation);
      while (this.#pending.size > MAX_PENDING_BINDING_COMPENSATIONS) {
        const oldest = this.#pending.keys().next().value;
        if (oldest === undefined) break;
        this.#pending.delete(oldest);
      }
      return false;
    }
  }

  async retry(
    release: (bindingId: string, expectedRevision: number) => Promise<unknown>,
  ): Promise<number> {
    let released = 0;
    for (const compensation of this.values()) {
      if (await this.release(compensation, release)) released += 1;
    }
    return released;
  }
}

export const componentBindingCompensations =
  new ComponentBindingCompensationQueue();

export async function compensateComponentBindings(
  bindings: ReadonlyArray<ComponentBindingCompensation>,
  release: (bindingId: string, expectedRevision: number) => Promise<unknown>,
  queue = componentBindingCompensations,
): Promise<ReadonlyArray<ComponentBindingCompensation>> {
  const failed: ComponentBindingCompensation[] = [];
  for (const binding of bindings) {
    if (!(await queue.release(binding, release))) failed.push(binding);
  }
  return failed;
}
