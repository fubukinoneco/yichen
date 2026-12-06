import assert from "node:assert/strict";
import test from "node:test";
import {
  addBookmark, advance, answerCheckpoint, chooseChoice, conditionMatches, createDemoPackage, createSession,
  getBacklinks, getCoverage, getPlayerView, getSemanticDependents, getSlideView, parseReadingPackage,
  projectReadingPackage, reduceReadingSession, resolveSourceSpan, restoreBookmark, restoreReadingSession,
  selectSlide, setRevealBoundary, validatePackage,
} from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";

for (const mode of ["academic", "textbook", "novel"] as const) test(`${mode}: synthetic material has complete shared research and strict valid graph`, () => {
  const pkg = createDemoPackage(mode);
  const result = validatePackage(pkg);
  assert.equal(result.valid, true, JSON.stringify(result.issues));
  assert.deepEqual(result.coverage, { total: 3, analysed: 3, excluded: 0, unreadable: 0, needsReview: 0, unaccountedBlockIds: [], requiredGapBlockIds: [], complete: true });
  assert.equal(pkg.meta.synthetic, true);
  assert.ok(pkg.sources.every((source) => source.synthetic));
  assert.ok(pkg.references.every((reference) => reference.checkLevel === "supplied_only" && reference.canonicalUrl === null));
  assert.deepEqual(createDemoPackage(mode), pkg);
  assert.deepEqual(restoreReadingSession(pkg, createSession(pkg)), createSession(pkg));
});

test("strict schema rejects unknown root/nested fields and executable block kinds", () => {
  const pkg = createDemoPackage();
  assert.equal(validatePackage({ ...pkg, surprise: true }).valid, false);
  assert.equal(validatePackage({ ...pkg, knowledge: [{ ...pkg.knowledge[0]!, script: "return success" }, ...pkg.knowledge.slice(1)] }).valid, false);
  assert.equal(validatePackage({ ...pkg, scenes: [{ ...pkg.scenes[0]!, beats: [{ ...pkg.scenes[0]!.beats[0]!, body: [{ kind: "script", code: "alert(1)" }] }] }, ...pkg.scenes.slice(1)] }).valid, false);
  assert.throws(() => parseReadingPackage({ ...pkg, unexpected: [] }), /reading_package_invalid/);
});

test("source spans use code points, exact quotes and frozen source versions", () => {
  const pkg = createDemoPackage();
  pkg.sources[0]!.blocks[0]!.text = "甲😀乙";
  Object.assign(pkg.sources[0]!.spans[0]!, { start: 1, end: 2, exactQuote: "😀", prefix: "甲", suffix: "乙" });
  pkg.evidence[0]!.shortQuote = "😀";
  assert.equal(resolveSourceSpan(pkg, "span1")?.text, "😀");
  assert.equal(validatePackage(pkg).valid, true);
  pkg.sources[0]!.spans[0]!.end = 3;
  assert.equal(resolveSourceSpan(pkg, "span1"), null);
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "span.quote"));
  pkg.sources[0]!.spans[0]!.end = 2;
  pkg.sources[0]!.spans[0]!.sourceVersion = "different_v2";
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "span.binding"));
});

test("evidence quotes and source bindings cannot be fabricated", () => {
  const pkg = createDemoPackage();
  pkg.evidence[0]!.shortQuote = "This sentence never occurred.";
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "evidence.quote"));
  pkg.evidence[0]!.shortQuote = "";
  pkg.evidence[0]!.sourceRef = "missing_source";
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "evidence.source"));
});

test("chapter summaries cannot count as paragraph research", () => {
  const pkg = createDemoPackage();
  pkg.studies[1]!.level = "chapter";
  assert.deepEqual(getCoverage(pkg).unaccountedBlockIds, ["p2"]);
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "coverage.unaccounted"));
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "coverage.false_completion"));
});

test("recording required gaps cannot masquerade as a usable complete package", () => {
  const pkg = createDemoPackage();
  pkg.studies[1]!.treatment = "unreadable";
  pkg.studies[1]!.gapReason = "The source is unreadable.";
  pkg.sources[0]!.blocks[1]!.quality = "unreadable";
  pkg.meta.completionLevel = "usable_with_gaps";
  assert.equal(getCoverage(pkg).complete, false);
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "coverage.required_gap"));
  pkg.meta.allowedGapBlockIds = ["p2"];
  assert.ok(validatePackage(pkg).issues.some((issue) => issue.code === "scope.gap"));
});

test("relationships, semantic revisions and tables receive real validation", () => {
  const pkg = createDemoPackage();
  pkg.relations[0]!.toRef = "nonexistent";
  pkg.explanations[0]!.semanticDependencies[0]!.revision = 2;
  const table = pkg.slides[1]!.body[0]!;
  if (table.kind === "table") table.rows[0]! = ["missing value"];
  const codes = validatePackage(pkg).issues.map((issue) => issue.code);
  assert.ok(codes.includes("ref.unresolved"));
  assert.ok(codes.includes("dependency.stale"));
  assert.ok(codes.includes("content.table"));
});

test("automatic cycles, unreachable nodes and broken convergence are rejected", () => {
  const cycle = createDemoPackage(); cycle.scenes[0]!.nextSceneId = "intro";
  assert.ok(validatePackage(cycle).issues.some((issue) => issue.code === "graph.automatic_cycle"));
  const unreachable = createDemoPackage(); unreachable.scenes[0]!.nextSceneId = "ending";
  assert.ok(validatePackage(unreachable).issues.some((issue) => issue.code === "graph.unreachable"));
  const convergence = createDemoPackage(); convergence.choices[0]!.returnSceneId = "intro";
  assert.ok(validatePackage(convergence).issues.some((issue) => issue.code === "graph.no_convergence"));
});

test("ordinary references and navigation cannot cross original/adaptation worlds", () => {
  const pkg = createDemoPackage("novel");
  pkg.meta.worlds.push({ id: "alternate", kind: "adaptation", title: "Explicit alternate world", entrySceneId: "branch_example" });
  pkg.scenes[2]!.worldId = "alternate";
  pkg.knowledge[0]!.epistemicKind = "adaptation";
  const codes = validatePackage(pkg).issues.map((issue) => issue.code);
  assert.ok(codes.includes("world.reference"));
  assert.ok(codes.includes("world.adaptation"));
});

test("novel projection removes future text, relationships, backlinks and derived metadata", () => {
  const pkg = createDemoPackage("novel");
  const session = createSession(pkg);
  const projection = projectReadingPackage(pkg, session);
  const serialised = JSON.stringify(projection);
  assert.equal(session.revealBoundary, 0);
  for (const secret of ["报时锤", "span3", "relation2", '"id":"k3"', '"id":"branch_limit"']) assert.ok(!serialised.includes(secret), secret);
  assert.deepEqual(getBacklinks(pkg, "span3", session), []);
  assert.equal(projection.meta.overview.centralAnswer, "");
  assert.equal(projection.sources[0]!.blocks.length, 2);
  pkg.meta.title = "报时锤就是答案"; pkg.meta.description = "报时锤说明了一切"; pkg.sources[0]!.title = "报时锤";
  assert.ok(!JSON.stringify(projectReadingPackage(pkg, session)).includes("报时锤"));
  const revealed = setRevealBoundary(pkg, session, 2).session;
  assert.ok(JSON.stringify(projectReadingPackage(pkg, revealed)).includes("报时锤"));
  assert.equal(revealed.worldId, session.worldId);
});

test("future semantic dependencies and relationship endpoints cannot be revealed early", () => {
  const pkg = createDemoPackage("novel");
  pkg.explanations[2]!.visibility.minReveal = 0;
  pkg.relations[1]!.visibility.minReveal = 0;
  const codes = validatePackage(pkg).issues.map((issue) => issue.code);
  assert.ok(codes.includes("visibility.dependency"));
  assert.ok(codes.includes("visibility.relation"));
});

test("hidden condition/effect references cannot leak through otherwise visible choices", () => {
  const pkg = createDemoPackage("novel"); const session = createSession(pkg);
  pkg.choices[0]!.condition = { kind: "chosen", choiceId: "choice_limit" };
  pkg.choices[2]!.effects.push({ kind: "focus_unit", unitId: "u3" });
  const projection = projectReadingPackage(pkg, session);
  assert.ok(!projection.choices.some((choice) => choice.id === "choice_example" || choice.id === "choice_continue"));
  assert.ok(!JSON.stringify(projection).includes("choice_limit"));
});

test("branch alternatives return to the same prewritten convergence without generation", () => {
  const pkg = createDemoPackage();
  const initial = createSession(pkg);
  const decision = advance(pkg, initial).session;
  assert.equal(decision.sceneId, "decision");
  assert.equal(advance(pkg, decision).reason, "choice_required");
  const example = chooseChoice(pkg, decision, "choice_example").session;
  const limit = chooseChoice(pkg, decision, "choice_limit").session;
  assert.notEqual(getPlayerView(pkg, example).beat?.body[0]!, getPlayerView(pkg, limit).beat?.body[0]!);
  assert.equal(advance(pkg, example).session.sceneId, "join");
  assert.equal(advance(pkg, limit).session.sceneId, "join");
  assert.equal(chooseChoice(pkg, decision, "not_a_choice").changed, false);
  assert.deepEqual(initial.choices, []);
});

test("checkpoint feedback is deterministic, not inferred mastery, and ending is reachable", () => {
  const pkg = createDemoPackage("textbook");
  let session = advance(pkg, createSession(pkg)).session;
  session = chooseChoice(pkg, session, "choice_continue").session;
  session = advance(pkg, session).session;
  assert.equal(session.sceneId, "check");
  assert.equal(advance(pkg, session).reason, "checkpoint_required");
  session = answerCheckpoint(pkg, session, "checkpoint", "option_overclaim").session;
  assert.equal(session.attempts[0]!.outcome, "incorrect");
  assert.equal(answerCheckpoint(pkg, session, "checkpoint", "fake").changed, false);
  session = advance(pkg, session).session;
  session = advance(pkg, session).session;
  assert.equal(getPlayerView(pkg, session).ended, true);
  session = advance(pkg, session).session;
  assert.ok(session.readSceneIds.includes("ending"));
  assert.equal(advance(pkg, session).reason, "reading_complete");
});

test("courseware has an independent cursor, settings and bookmarks restore locally", () => {
  const pkg = createDemoPackage(); const initial = createSession(pkg);
  let session = selectSlide(pkg, initial, "slide2").session;
  assert.equal(session.sceneId, "intro");
  assert.equal(getSlideView(pkg, session).slide?.id, "slide2");
  session = reduceReadingSession(pkg, session, { type: "settings", patch: { fontSize: 22, highContrast: true } }).session;
  session = addBookmark(pkg, session, "my exact position").session;
  const next = advance(pkg, session).session;
  const restored = restoreBookmark(pkg, next, "bookmark_1").session;
  assert.equal(restored.sceneId, "intro"); assert.equal(restored.slideId, "slide2");
  assert.equal(restored.settings.fontSize, 22);
  assert.deepEqual(restoreReadingSession(pkg, JSON.parse(JSON.stringify(restored))), restored);
  assert.equal(initial.settings.fontSize, 18);
});

test("courseware reveals and hides prewritten blocks without moving the novel cursor", () => {
  const pkg = createDemoPackage();
  let session = selectSlide(pkg, createSession(pkg), "slide2").session;
  assert.equal(getSlideView(pkg, session).visibleBody.length, 0);
  session = reduceReadingSession(pkg, session, { type: "slide_step", direction: 1 }).session;
  assert.equal(getSlideView(pkg, session).visibleBody.length, 1);
  session = reduceReadingSession(pkg, session, { type: "slide_step", direction: 1 }).session;
  assert.equal(getSlideView(pkg, session).visibleBody.length, 2);
  session = reduceReadingSession(pkg, session, { type: "slide_step", direction: -1 }).session;
  assert.equal(getSlideView(pkg, session).visibleBody.length, 1);
  assert.equal(session.sceneId, "intro");
});

test("novel advancement and explicit unit starts preserve a still-visible courseware cursor", () => {
  const pkg = createDemoPackage();
  let session = selectSlide(pkg, createSession(pkg), "slide3").session;
  session = reduceReadingSession(pkg, session, { type: "slide_step", direction: 1 }).session;
  const coursewareCursor = { slideId: session.slideId, slideStep: session.slideStep };
  session = advance(pkg, session).session;
  assert.equal(session.sceneId, "decision"); assert.equal(session.unitId, "u2");
  assert.deepEqual({ slideId: session.slideId, slideStep: session.slideStep }, coursewareCursor);
  session = chooseChoice(pkg, session, "choice_example").session;
  assert.deepEqual({ slideId: session.slideId, slideStep: session.slideStep }, coursewareCursor);
  const route = { choices: session.choices, readSceneIds: session.readSceneIds, attempts: session.attempts };
  session = reduceReadingSession(pkg, session, { type: "start_unit", unitId: "u1" }).session;
  assert.equal(session.sceneId, "intro"); assert.equal(session.beatIndex, 0);
  assert.deepEqual({ slideId: session.slideId, slideStep: session.slideStep }, coursewareCursor);
  assert.deepEqual({ choices: session.choices, readSceneIds: session.readSceneIds, attempts: session.attempts }, route);
  assert.deepEqual(restoreReadingSession(pkg, JSON.parse(JSON.stringify(session))), session);
});

test("a route change only relocates courseware when its old slide is no longer visible", () => {
  const pkg = createDemoPackage();
  let session = selectSlide(pkg, createSession(pkg), "slide3").session;
  session = reduceReadingSession(pkg, session, { type: "slide_step", direction: 1 }).session;
  session = advance(pkg, session).session;
  pkg.slides[2]!.visibility.routes = ["main"];
  pkg.scenes.find(scene => scene.id === "branch_example")!.routeId = "example_route";
  const next = chooseChoice(pkg, session, "choice_example");
  assert.equal(next.changed, true); assert.equal(next.session.routeId, "example_route");
  assert.equal(next.session.slideId, "slide2"); assert.equal(next.session.slideStep, 0);
  assert.deepEqual(restoreReadingSession(pkg, JSON.parse(JSON.stringify(next.session))), next.session);
  assert.equal(session.slideId, "slide3"); assert.equal(session.slideStep, 1);
});

test("session import rejects stale versions, invalid references, forged results and hidden bookmarks", () => {
  const pkg = createDemoPackage(); const session = createSession(pkg);
  assert.throws(() => restoreReadingSession(pkg, { ...session, packageRevision: 100 }), /mismatch/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, worldId: "other" }), /world_invalid/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, sceneId: "missing" }), /cursor_invalid/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, beatIndex: -1 }), /invalid/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, settings: { ...session.settings, volume: 5 } }), /volume_invalid/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, attempts: [{ checkpointId: "checkpoint", optionId: "option_overclaim", outcome: "correct" }] }), /forged_outcome/);
  assert.throws(() => restoreReadingSession(pkg, { ...session, surprise: "value" }), /unknown_fields/);
  const novel = createDemoPackage("novel"); const reader = createSession(novel);
  assert.throws(() => restoreReadingSession(novel, { ...reader, bookmarks: [{ id: "b", label: "future", sceneId: "recap", beatIndex: 0, slideId: "slide3", worldId: "original" }] }), /bookmark_invalid/);
});

test("lowering disclosure prunes hidden route history and bookmarks without changing the package", () => {
  const pkg = createDemoPackage("novel");
  let session = setRevealBoundary(pkg, createSession(pkg), 2).session;
  session = advance(pkg, session).session;
  session = chooseChoice(pkg, session, "choice_limit").session;
  session = addBookmark(pkg, session, "future route").session;
  const reduced = setRevealBoundary(pkg, session, 0);
  assert.equal(reduced.changed, true);
  assert.equal(reduced.session.choices.length, 0);
  assert.equal(reduced.session.bookmarks.length, 0);
  assert.equal(getPlayerView(pkg, reduced.session).scene?.id, "intro");
  assert.equal(pkg.sources[0]!.blocks.length, 3);
});

test("backlinks connect source spans through evidence to both views; semantic closure includes inline text", () => {
  const pkg = createDemoPackage();
  const links = getBacklinks(pkg, "span2", createSession(pkg));
  assert.ok(links.some((link) => link.kind === "evidence"));
  assert.ok(links.some((link) => link.kind === "study"));
  assert.ok(links.some((link) => link.kind === "scene"));
  assert.ok(links.some((link) => link.kind === "slide"));
  const dependents = getSemanticDependents(pkg, ["k2"]);
  assert.ok(dependents.includes("x2")); assert.ok(dependents.includes("slide2"));
  assert.ok(dependents.some((id) => id.startsWith("content_")));
});

test("answer condition uses the latest explicit attempt, not an old correct guess", () => {
  const pkg = createDemoPackage(); let session = createSession(pkg);
  session = answerCheckpoint(pkg, session, "checkpoint", "option_careful").session;
  session = answerCheckpoint(pkg, session, "checkpoint", "option_overclaim").session;
  assert.equal(conditionMatches({ kind: "answer_is", checkpointId: "checkpoint", optionId: "option_careful" }, session), false);
});

test("skipping a checkpoint records an incomplete attempt, unlocks reading and can later be answered", () => {
  const pkg = createDemoPackage("textbook"); let session = createSession(pkg);
  session = reduceReadingSession(pkg, session, { type: "start_unit", unitId: "u2" }).session;
  session = chooseChoice(pkg, session, "choice_continue").session; session = advance(pkg, session).session;
  assert.equal(session.sceneId, "check");
  const skipped = reduceReadingSession(pkg, session, { type: "skip_checkpoint", checkpointId: "checkpoint" });
  assert.equal(skipped.changed, true); assert.deepEqual(skipped.session.attempts.at(-1), { checkpointId: "checkpoint", optionId: null, outcome: "skipped" });
  assert.deepEqual(restoreReadingSession(pkg, skipped.session).attempts, skipped.session.attempts);
  assert.equal(advance(pkg, skipped.session).session.sceneId, "recap");
  const answered = reduceReadingSession(pkg, skipped.session, { type: "answer", checkpointId: "checkpoint", optionId: "option_careful" });
  assert.equal(answered.session.attempts.at(-1)?.outcome, "correct"); assert.equal(session.attempts.length, 0);
});
