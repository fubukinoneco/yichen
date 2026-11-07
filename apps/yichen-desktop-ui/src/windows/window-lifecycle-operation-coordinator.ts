export type WindowLifecycleOperationContext = Readonly<{
  generation: number;
}>;

export type WindowLifecycleOperationMetrics = Readonly<{
  generation: number;
  pending: number;
  running: boolean;
}>;

/**
 * Serializes every operation that can change a window projection and its
 * runtime owner. UI reducers remain synchronous, while async layout/runtime
 * work cannot overtake another projection transition.
 */
export class WindowLifecycleOperationCoordinator {
  private tail: Promise<void> = Promise.resolve();
  private generation = 0;
  private pending = 0;
  private running = false;

  run<T>(
    operation: (context: WindowLifecycleOperationContext) => Promise<T>,
  ): Promise<T> {
    const context = Object.freeze({ generation: ++this.generation });
    this.pending += 1;
    const execute = async () => {
      this.running = true;
      try {
        return await operation(context);
      } finally {
        this.running = false;
        this.pending -= 1;
      }
    };
    const result = this.tail.then(execute, execute);
    this.tail = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  }

  snapshot(): WindowLifecycleOperationMetrics {
    return Object.freeze({
      generation: this.generation,
      pending: this.pending,
      running: this.running,
    });
  }

  async synchronize(): Promise<void> {
    await this.tail;
  }
}

export const windowLifecycleOperations =
  new WindowLifecycleOperationCoordinator();
