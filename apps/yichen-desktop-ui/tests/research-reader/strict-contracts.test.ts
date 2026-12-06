import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage, createSession, buildQuestionTask, describeReadingForms, validateSchema, validatePackage, validatePlayableGraph, validateReadingQuestion, validateReadingAnswer, parseReadingAnswer, type FrozenQuestionContext, type ReadingAnswer } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { readingPackageSchema, readingQuestionSchema, readingAnswerSchema } from "../../../../components/system/yichen.research_reader/frontend/domain/schema.js";
import packageJson from "../../../../components/system/yichen.research_reader/schemas/reading-package.schema.json" with { type: "json" };
import questionJson from "../../../../components/system/yichen.research_reader/schemas/reading-question.schema.json" with { type: "json" };
import answerJson from "../../../../components/system/yichen.research_reader/schemas/reading-answer.schema.json" with { type: "json" };

const profile = { level: "beginner", priorKnowledge: [], mathLevel: "basic", language: "zh-CN", goal: "Study the exact supplied source." };
function question(pkg = createDemoPackage(), presentation: "visual_novel" | "courseware" = "visual_novel"): FrozenQuestionContext {
  return buildQuestionTask({ assetBindings: [], identity: { requestRef: "question-one", idempotencyKey: "submit-one", targetRef: "answer-target", targetRevision: 1, scopeRef: "scope-one", publicationIntentRef: "intent-one", expectedHeadRevision: 1 },
    package: pkg, session: createSession(pkg), question: "What can the first observation establish?", selectedSpanRefs: ["span1"], includeCurrentContext: true, presentation, profile, outputTargets: ["explanation"] }).snapshot;
}
function answer(pkg: ReturnType<typeof createDemoPackage>, q: FrozenQuestionContext): ReadingAnswer {
  return { id: "answer-one", revision: 1, schemaVersion: "reading-answer-v1", questionRef: q.requestRef, targetRef: q.targetRef, packageId: pkg.meta.id, packageRevision: pkg.meta.revision,
    completionLevel: "complete", worldId: q.worldId, visibility: { minReveal: 0, placeholderTitle: "", routes: [] }, semanticDependencies: [{ ref: "k1", revision: 1 }],
    answerBlocks: [{ id: "answer-text", kind: "text", text: "The observation is bounded by the supplied conditions.", knowledgeIds: ["k1"], evidenceIds: ["e1"], visibility: { minReveal: 0, placeholderTitle: "", routes: [] }, semanticDependencies: [{ ref: "k1", revision: 1 }] }],
    knowledgeRefs: ["k1"], newEvidenceRows: [], sourceCheckLevel: "supplied_only", assumptions: [], unresolvedPoints: [], relatedUnitIds: ["u1"], suggestedNextActions: [],
    sceneEntryId: null, optionalSceneRows: [], optionalChoiceRows: [], slideEntryId: null, optionalSlideRows: [], optionalPresenterRows: [], optionalReferenceRows: [], correctionProposal: null, correctionCandidate: null };
}

test("published package and question/answer JSON schemas are generated from the same closed runtime contracts", () => {
  assert.deepEqual(packageJson, readingPackageSchema); assert.deepEqual(questionJson, readingQuestionSchema); assert.deepEqual(answerJson, readingAnswerSchema);
});

test("mode rows require their own typed data, preserve unknown numeric facts and reject foreign mode fields", () => {
  const pkg = createDemoPackage(); assert.equal(validatePackage(pkg).valid, true);
  const experiment = pkg.modeDetails.find(row => row.mode === "academic" && row.category === "experiment"); assert.ok(experiment);
  if (experiment.mode !== "academic" || experiment.category !== "experiment") throw new Error("fixture mode");
  assert.equal(experiment.analysis.sampleSize, null); assert.equal(experiment.analysis.metrics[0]!.uncertainty, null);
  const form = describeReadingForms(pkg).find(form => form.id === "A01")!;
  assert.deepEqual(validateSchema({ recordKind: "ModeDetail", value: { ...experiment, analysis: { ...experiment.analysis, sampleSize: 12_000_000 } } }, form.schema), []);
  const malformed = structuredClone(pkg); (malformed.modeDetails[0] as unknown as Record<string, unknown>).analysis = { eventId: "k1" };
  const invalid = validatePackage(malformed); assert.equal(invalid.valid, false);
  for (const issue of invalid.issues) { assert.equal(typeof issue.fieldRef, "string"); assert.ok(issue.fieldRef.length > 0); assert.equal(Object.hasOwn(issue, "path"), false); }
  const wrongReference = createDemoPackage("textbook"); const row = wrongReference.modeDetails.find(row => row.mode === "textbook" && row.category === "misconception"); assert.ok(row);
  if (row.mode === "textbook" && row.category === "misconception") row.analysis.correctiveExplanationRef = "missing-explanation";
  assert.ok(validatePackage(wrongReference).issues.some(issue => issue.code === "mode.reference"));
});

test("C04 accepts the declared four endpoint families without invented pairs, and rejects directed requires cycles", () => {
  const pkg = createDemoPackage(); pkg.relations[0]!.fromRef = "span1"; pkg.relations[0]!.toRef = "u2";
  assert.equal(validatePackage(pkg).valid, true);
  pkg.relations[0]!.kind = "knows"; assert.equal(validatePackage(pkg).valid, true);
  pkg.relations[0]!.toRef = "x1"; assert.ok(validatePackage(pkg).issues.some(issue => issue.code === "ref.unresolved"));
  const cyclic = createDemoPackage(); cyclic.relations[1]!.kind = "requires"; cyclic.relations[1]!.fromRef = "k2"; cyclic.relations[1]!.toRef = "k1";
  assert.ok(validatePackage(cyclic).issues.some(issue => issue.code === "relation.requires_cycle"));
});

test("playable validation checks actual target conditions, unconditional fallback and bounded state proofs", () => {
  const pkg = createDemoPackage(); pkg.scenes.find(scene => scene.id === "branch_example")!.entryCondition = { kind: "chosen", choiceId: "choice_example" };
  assert.equal(validatePackage(pkg).valid, true);
  const locked = createDemoPackage(); locked.scenes.find(scene => scene.id === "branch_example")!.entryCondition = { kind: "chosen", choiceId: "choice_limit" };
  assert.ok(validatePackage(locked).issues.some(issue => issue.code === "graph.condition_unreachable"));
  const noFallback = createDemoPackage(); for (const choice of noFallback.choices) choice.condition = { kind: "visited", sceneId: "intro" };
  assert.ok(validatePackage(noFallback).issues.some(issue => issue.code === "graph.choice_fallback"));
  assert.ok(validatePlayableGraph(createDemoPackage(), 1).issues.some(issue => issue.code === "graph.state_limit"));
});

test("Q01 freezes precise source, version, profile and presentation, and refuses hidden or unselected context", () => {
  const pkg = createDemoPackage(); const q = question(pkg); assert.deepEqual(validateReadingQuestion(q, pkg), []);
  assert.equal(q.presentation, "visual_novel"); assert.equal(q.slideId, null); assert.deepEqual(q.profile, profile);
  const courseware = question(pkg, "courseware"); assert.equal(courseware.presentation, "courseware"); assert.equal(courseware.sceneId, null); assert.equal(courseware.slideId, "slide1");
  const unknown = { ...q, undeclaredAuthority: "anything" }; assert.ok(validateReadingQuestion(unknown, pkg).length);
  const novel = createDemoPackage("novel"); const hidden = question(novel); hidden.selectedSpanRefs = ["span3"];
  assert.ok(validateReadingQuestion(hidden, novel).some(issue => issue.code === "question.reference"));
  const stale = { ...q, packageRevision: 2 }; assert.ok(validateReadingQuestion(stale, pkg).some(issue => issue.code === "question.binding"));
  const prior = { ...q, selectedPriorAnswerRefs: ["answer-from-another-context"] }; assert.ok(validateReadingQuestion(prior, pkg).some(issue => issue.code === "question.prior_answer"));
});

test("Q02 is source-bound structured data, never a summary string or cross-target replacement", () => {
  const pkg = createDemoPackage(); const q = question(pkg); const value = answer(pkg, q);
  assert.deepEqual(validateReadingAnswer(value, q, pkg), []); assert.deepEqual(parseReadingAnswer(value, q, pkg), value);
  assert.notEqual(parseReadingAnswer(value, q, pkg), value);
  assert.ok(validateReadingAnswer({ ...value, targetRef: "another-target" }, q, pkg).some(issue => issue.code === "answer.binding"));
  assert.ok(validateReadingAnswer("an unstructured summary", q, pkg).length);
  const extra = structuredClone(value); extra.answerBlocks[0]!.id = pkg.knowledge[0]!.body[0]!.id;
  assert.ok(validateReadingAnswer(extra, q, pkg).some(issue => issue.code === "answer.id_conflict"));
  const needSlides = { ...q, outputTargets: ["explanation", "slides"] as FrozenQuestionContext["outputTargets"] };
  assert.ok(validateReadingAnswer(value, needSlides, pkg).some(issue => issue.code === "answer.missing_output"));
  assert.deepEqual(validateReadingAnswer({ ...value, completionLevel: "incomplete", unresolvedPoints: ["Slides were not delivered."] }, needSlides, pkg), []);
});

test("Q02 supplements reuse actual graph checks and reject conditional dead ends without altering the baseline", () => {
  const pkg = createDemoPackage(); const original = JSON.stringify(pkg); const q = question(pkg); const value = answer(pkg, q);
  const scene = structuredClone(pkg.scenes[0]!); scene.id = "supplement-scene"; scene.ending = "complete"; scene.nextSceneId = null; scene.kind = "ending";
  scene.beats[0]!.id = "supplement-beat"; scene.beats[0]!.body[0]!.id = "supplement-block";
  value.sceneEntryId = scene.id; value.optionalSceneRows = [scene];
  assert.deepEqual(validateReadingAnswer(value, q, pkg), []); assert.equal(JSON.stringify(pkg), original);
  scene.ending = null; scene.nextSceneId = scene.id;
  assert.ok(validateReadingAnswer(value, q, pkg).some(issue => issue.code === "answer.graph.condition_trap"));
});

test("Q02 cannot cite visible material outside its actual source allowlist or hide an undeclared correction", () => {
  const pkg = createDemoPackage(); const q = question(pkg); q.authorisedBlockIds = ["p1"]; q.knowledgeIds = ["k1"]; q.evidenceIds = ["e1"];
  const value = answer(pkg, q); value.answerBlocks[0] = { ...value.answerBlocks[0]!, kind: "text", text: "Outside context", knowledgeIds: ["k2"], evidenceIds: ["e2"] };
  assert.ok(validateReadingAnswer(value, q, pkg).some(issue => issue.code === "answer.reference"));
  const all = question(pkg); const correction = answer(pkg, all); const candidate = createDemoPackage(); candidate.meta.revision = 2; candidate.knowledge[0]!.statement = "An unversioned changed statement";
  correction.correctionCandidate = { baselineRevision: 1, changedRefs: [], updatedRefs: [], unchangedProofs: [], package: candidate };
  assert.ok(validateReadingAnswer(correction, all, pkg).some(issue => issue.code === "answer.correction_changes"));
});
