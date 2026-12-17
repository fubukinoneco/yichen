export type WindowLifecycleOperationContext = Readonly<{
  generation: number;
  awaitRemotePreparation<T>(response: Promise<T>): Promise<T>;
}>;

export type WindowLifecycleOperationMetrics = Readonly<{
  generation: number;
  pending: number;
  running: boolean;
}>;

/**
 * Serializes layout commits and runtime owner transitions. An ordinary,
 * reducer-only open can run during a remote component preparation wait, but
 * cannot pass any earlier queued lifecycle transaction.
 */
export class WindowLifecycleOperationCoordinator {
  private tail: Promise<void> = Promise.resolve();
  private generation = 0;
  private pending = 0;
  private runningGeneration: number | null = null;
  private remotePreparation = false;

  run<T>(
    operation: (context: WindowLifecycleOperationContext) => Promise<T>,
  ): Promise<T> {
    const generation = ++this.generation;
    this.pending += 1;
    const execute = async () => {
      this.runningGeneration = generation;
      const context: WindowLifecycleOperationContext = Object.freeze({
        generation,
        awaitRemotePreparation: async <Result>(response: Promise<Result>) => {
          if (this.runningGeneration !== generation) return response;
          this.remotePreparation = true;
          try {
            return await response;
          } finally {
            if (this.runningGeneration === generation) {
              this.remotePreparation = false;
            }
          }
        },
      });
      try {
        return await operation(context);
      } finally {
        this.remotePreparation = false;
        this.runningGeneration = null;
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

  async runIndependentOpen(open: () => undefined): Promise<void> {
    if (this.remotePreparation && this.pending === 1) {
      open();
      return;
    }
    await this.run(async () => open());
  }

  snapshot(): WindowLifecycleOperationMetrics {
    return Object.freeze({
      generation: this.generation,
      pending: this.pending,
      running: this.runningGeneration !== null,
    });
  }

  async synchronize(): Promise<void> {
    await this.tail;
  }
}

export const windowLifecycleOperations =
  new WindowLifecycleOperationCoordinator();
