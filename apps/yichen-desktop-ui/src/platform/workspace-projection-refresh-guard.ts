export type WorkspaceProjectionRefreshTicket = Readonly<{
  workspaceId: string;
  epoch: number;
  generation: number;
}>;

export class WorkspaceProjectionRefreshGuard {
  #epoch = 0;
  readonly #generations = new Map<string, number>();

  begin(workspaceId: string): WorkspaceProjectionRefreshTicket {
    const generation = (this.#generations.get(workspaceId) ?? 0) + 1;
    this.#generations.set(workspaceId, generation);
    return { workspaceId, epoch: this.#epoch, generation };
  }

  invalidateAll(): void {
    this.#epoch += 1;
    this.#generations.clear();
  }

  captureEpoch(): number {
    return this.#epoch;
  }

  isCurrentEpoch(epoch: number): boolean {
    return epoch === this.#epoch;
  }

  isCurrent(ticket: WorkspaceProjectionRefreshTicket): boolean {
    return (
      ticket.epoch === this.#epoch &&
      this.#generations.get(ticket.workspaceId) === ticket.generation
    );
  }
}
