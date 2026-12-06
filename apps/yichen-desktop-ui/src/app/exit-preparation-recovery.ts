import { exitPreparationIsTerminal } from "../core/exit-view.js";

export interface ExitPreparationHold {
  release(): void;
}

export class ExitPreparationRecovery {
  terminalPending = false;
  private terminalHold: ExitPreparationHold | undefined;

  prepare(acquire: () => Promise<ExitPreparationHold>): Promise<ExitPreparationHold> {
    return this.terminalHold === undefined
      ? acquire()
      : Promise.resolve(this.terminalHold);
  }

  noteFailure(error: unknown): boolean {
    this.terminalPending ||= exitPreparationIsTerminal(error);
    return this.terminalPending;
  }

  finish(hold: ExitPreparationHold | undefined, accepted: boolean): void {
    // Terminal admission cannot be rolled back. Keep the original save fence
    // across explicit exit retries instead of reopening personal editing.
    if (this.terminalPending) {
      this.terminalHold ??= hold;
    } else if (!accepted) {
      hold?.release();
    }
  }
}
