import { canonicalReadingJson } from "./json.js";
import { isPlainObject } from "./records.js";
import type { ReadingAnswer, ReadingPackage } from "./types.js";
import type { TaskBaselineReference } from "../task-owner-state.js";

export interface QuestionCorrectionSourceProjection {
  format: "reading-correction-source-projection";
  version: 1;
  baselineNamespace: string;
  baselineSha256: string;
}

/** Frozen source bytes already belong to the separately verified baseline, not to another mutable copy. */
export function projectQuestionAnswerWire(answer: ReadingAnswer | null): unknown {
  if (!answer?.correctionCandidate) return answer;
  const { sources: _frozenSources, ...mutablePackage } = answer.correctionCandidate.package;
  return { ...answer, correctionCandidate: { ...answer.correctionCandidate, package: mutablePackage } };
}

export function questionCorrectionSourceProjection(answer: ReadingAnswer | null, baseline: TaskBaselineReference | null): QuestionCorrectionSourceProjection | null {
  if (!answer?.correctionCandidate) return null;
  if (!baseline) throw new Error("reader.task_document.baseline_required");
  return { format: "reading-correction-source-projection", version: 1, baselineNamespace: baseline.namespace, baselineSha256: baseline.sha256 };
}

export function restoreQuestionAnswerWire(value: unknown, projection: unknown, reference: TaskBaselineReference | null, baseline: ReadingPackage | null): unknown {
  const candidate = isPlainObject(value) ? value.correctionCandidate : null;
  if (candidate === null) {
    if (projection !== null) throw new Error("reader.task_document.invalid_correction_projection");
    return value;
  }
  if (!isPlainObject(value) || !isPlainObject(candidate) || !isPlainObject(candidate.package) || Object.hasOwn(candidate.package, "sources")
    || !reference || !baseline || !isPlainObject(projection) || Object.keys(projection).sort().join(",") !== "baselineNamespace,baselineSha256,format,version"
    || projection.format !== "reading-correction-source-projection" || projection.version !== 1 || projection.baselineNamespace !== reference.namespace || projection.baselineSha256 !== reference.sha256) throw new Error("reader.task_document.invalid_correction_projection");
  return { ...value, correctionCandidate: { ...candidate, package: { ...candidate.package, sources: baseline.sources } } };
}

export function questionAnswerWireBytes(answer: ReadingAnswer): number {
  return new TextEncoder().encode(canonicalReadingJson(projectQuestionAnswerWire(answer))).byteLength;
}
