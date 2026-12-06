import assert from "node:assert/strict";
import test from "node:test";
import { buildQuestionTask, createDemoPackage, projectReadingPackage, reduceReadingSession, validateReadingAnswer } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { canDisplayQuestion, compatibleQuestion, createAnswerPackage, defaultQuestionOptions, receiveQuestionAnswer, startAnswerPresentation, validateQuestionOptions, validateQuestionRecords } from "../../../../components/system/yichen.research_reader/frontend/question-state.js";
import { questionFixture } from "./question-fixture.js";
import { controllerFixture } from "./test-ports.js";
import { parseReaderState, serializeReaderState } from "../../../../components/system/yichen.research_reader/frontend/controller.js";

test("typed Q02 consumer validates the actual answer and treats duplicate delivery as idempotent, not a new answer", () => {
  const { pkg, context, answer } = questionFixture();
  assert.deepEqual(validateReadingAnswer(answer, context, pkg), []);
  const records = receiveQuestionAnswer([], context, answer, pkg);
  assert.equal(records.length, 1); assert.deepEqual(receiveQuestionAnswer(records, context, answer, pkg), records);
  assert.throws(() => receiveQuestionAnswer(records, context, { ...answer, assumptions: ["different body"] }, pkg), /delivery_conflict/);
  assert.throws(() => receiveQuestionAnswer([], context, { ...answer, targetRef: "wrong-target" }, pkg), /answer.binding/);
  assert.throws(() => validateQuestionRecords([{ ...records[0], question: "silently rebound question" }], pkg), /invalid_questions/);
});

test("Q02 supplementary choices and slides use separate real sessions without rewriting the baseline", () => {
  const { pkg, context, answer } = questionFixture(); const baseline = JSON.stringify(pkg);
  const entry = receiveQuestionAnswer([], context, answer, pkg)[0]!;
  const combined = createAnswerPackage(pkg, entry);
  const branch = startAnswerPresentation(pkg, entry, "visual_novel");
  const choice = reduceReadingSession(combined, branch.session, { type: "choose", choiceId: "fixture-answer-choice-explain" });
  assert.equal(choice.changed, true); assert.equal(choice.session.sceneId, "fixture-answer-explanation");
  const slides = startAnswerPresentation(pkg, entry, "courseware"); assert.equal(slides.session.slideId, "fixture-answer-slide");
  assert.equal(reduceReadingSession(combined, slides.session, { type: "slide_step", direction: 1 }).session.slideStep, 1);
  assert.equal(JSON.stringify(pkg), baseline);
  const newer = createDemoPackage(); newer.meta.revision = 2;
  assert.equal(compatibleQuestion(entry, newer), false); assert.throws(() => createAnswerPackage(newer, entry), /incompatible_answer/);
});

test("one controller owns draft options, validated Q02 records, projection transfer, reopen and stale-version isolation", async () => {
  const f = controllerFixture(); await f.controller.initialize(); await f.controller.useDemo("academic");
  const fixture = questionFixture(f.controller.getSnapshot().package); const baselineSession = structuredClone(f.controller.getSnapshot().session);
  f.controller.setQuestionDraft("A selected context question");
  f.controller.setQuestionOptions({ ...defaultQuestionOptions(), includeCurrentContext: false, selectedSpanRefs: ["span1"], depth: "rigorous", outputTargets: ["explanation", "slides"] });
  const input = f.controller.questionDraftInput();
  const built = buildQuestionTask({ ...input, assetBindings: [], identity: { requestRef: "preview-request", targetRef: "preview-target", targetRevision: 1, scopeRef: "preview-scope", publicationIntentRef: "preview-intent", idempotencyKey: "preview-key", expectedHeadRevision: 1 } });
  assert.equal(built.snapshot.presentation, "none"); assert.deepEqual(built.snapshot.attempts, []); assert.deepEqual(built.snapshot.selectedSpanRefs, ["span1"]);
  f.controller.acceptQuestionAnswer(fixture.context, fixture.answer);
  f.controller.openAnswerPresentation(fixture.context.requestRef, "visual_novel");
  f.controller.actOnAnswer({ type: "choose", choiceId: "fixture-answer-choice-explain" });
  assert.equal(f.controller.getSnapshot().answerPresentation?.session.sceneId, "fixture-answer-explanation");
  assert.deepEqual(f.controller.getSnapshot().session, baselineSession);
  await f.handoff(); await f.controller.dispose();
  const reopened = controllerFixture(f.storage); await reopened.controller.initialize();
  assert.equal(reopened.controller.getSnapshot().questions[0]?.answer?.id, fixture.answer.id);
  assert.equal(reopened.controller.getSnapshot().questionOptions.depth, "rigorous");
  assert.equal(reopened.controller.getSnapshot().answerPresentation?.session.sceneId, "fixture-answer-explanation");
  const broken = JSON.parse(new TextDecoder().decode(serializeReaderState(reopened.controller.getSnapshot())));
  broken.answerPresentation.session.worldId = "another-world";
  assert.throws(() => parseReaderState(new TextEncoder().encode(JSON.stringify(broken)), reopened.controller.getSnapshot()), /invalid/);
  const newer = createDemoPackage(); newer.meta.revision = 2; reopened.setImport(JSON.stringify(newer)); await reopened.controller.importPackage();
  assert.equal(reopened.controller.getSnapshot().questions.length, 1); assert.equal(compatibleQuestion(reopened.controller.getSnapshot().questions[0]!, newer), false);
  reopened.controller.openAnswerPresentation(fixture.context.requestRef, "visual_novel"); assert.equal(reopened.controller.getSnapshot().answerPresentation, null);
  assert.equal(parseReaderState(serializeReaderState(reopened.controller.getSnapshot()), reopened.controller.getSnapshot()).questions.length, 1);
  assert.equal(reopened.taskCalls(), 0); await reopened.controller.dispose();
});

test("answer presentation keeps the original question block allowlist even when baseline data is otherwise visible", () => {
  const { pkg, context, answer } = questionFixture();
  context.authorisedBlockIds = ["p1"]; context.outputTargets = ["explanation"];
  answer.optionalSceneRows = []; answer.optionalChoiceRows = []; answer.sceneEntryId = null;
  answer.optionalSlideRows = []; answer.optionalPresenterRows = []; answer.slideEntryId = null;
  const entry = receiveQuestionAnswer([], context, answer, pkg)[0]!;
  const combined = createAnswerPackage(pkg, entry);
  assert.deepEqual(combined.sources.flatMap(source => source.blocks.map(block => block.id)), ["p1"]);
  const session = startAnswerPresentation(pkg, entry, "explanation").session;
  const projection = projectReadingPackage(combined, session);
  assert.deepEqual(projection.sources.flatMap(source => source.blocks.map(block => block.id)), ["p1"]);
  assert.equal(projection.knowledge.some(knowledge => knowledge.id === "k2"), false);
  assert.deepEqual(pkg.sources[0]!.blocks.map(block => block.id), ["p1", "p2", "p3"]);
});

test("question options reject unknown fields and never restore hidden spans or answers from a different scope", async () => {
  const f = controllerFixture(); await f.controller.initialize(); await f.controller.useDemo("novel");
  assert.throws(() => validateQuestionOptions({ ...defaultQuestionOptions(), extraAuthority: true }), /invalid_question_options/);
  f.controller.setQuestionOptions({ ...defaultQuestionOptions(), selectedSpanRefs: ["span1", "span3"], selectedPriorAnswerRefs: ["unknown-answer"] });
  assert.deepEqual(f.controller.getSnapshot().questionOptions.selectedSpanRefs, ["span1"]); assert.deepEqual(f.controller.getSnapshot().questionOptions.selectedPriorAnswerRefs, []);
  const { pkg, context, answer } = questionFixture(); const entry = receiveQuestionAnswer([], context, answer, pkg)[0]!;
  assert.equal(canDisplayQuestion(entry, f.controller.getSnapshot().package, f.controller.getSnapshot().session), false);
  await f.controller.dispose();
});
