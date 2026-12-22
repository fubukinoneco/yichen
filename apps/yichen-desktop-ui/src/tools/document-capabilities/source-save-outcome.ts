/** The original-file owner proved that this exact attempt did not change the source. */
export class SourceSaveNotAppliedError extends Error {
  constructor(readonly code: string) {
    super(code);
    this.name = "SourceSaveNotAppliedError";
  }
}
