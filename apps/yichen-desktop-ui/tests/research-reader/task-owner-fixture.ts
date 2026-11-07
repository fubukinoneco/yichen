import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/fixture.js";
import { buildReadingTask } from "../../../../components/system/yichen.research_reader/frontend/domain/workbench.js";
import { createPreparedReaderTask } from "../../../../components/system/yichen.research_reader/frontend/task-owner-state.js";
import type { ReadingTaskInput } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";

/** Descriptor-only fixture. It grants no IO and is not evidence that a real Task or target exists. */
export function readerTaskEntry(index = 1, requestSuffix = "") {
  const uuid = `00000000-0000-4000-8000-${index.toString(16).padStart(12, "0")}`, pkg = createDemoPackage();
  const input: ReadingTaskInput = { identity: { requestRef: `request:${uuid}${requestSuffix}`, idempotencyKey: `submit:${uuid}`, targetRef: `target:${uuid}`, targetRevision: 1,
    scopeRef: `scope:${uuid}`, publicationIntentRef: `intent:${uuid}`, expectedHeadRevision: null }, assetBindings: [], mode: "academic",
    sourceVersions: pkg.meta.sourceVersions, overviewBlockIds: pkg.meta.overviewBlockIds, detailBlockIds: pkg.meta.detailBlockIds, allowedGapBlockIds: [],
    profile: { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "zh", goal: "Study the supplied text" }, externalResearch: "disabled", adaptation: false, revealBoundary: 0 };
  return createPreparedReaderTask({ identity: input.identity, kind: "reading", targetNamespace: `reading-task-${uuid}`,
    request: buildReadingTask(input), sourceVersions: input.sourceVersions, inputSha256: "a".repeat(64), targetBindingSha256: "b".repeat(64),
    baseline: null, cancelIdempotencyKey: `cancel:${uuid}` });
}
