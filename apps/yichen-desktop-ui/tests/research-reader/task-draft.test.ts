import assert from "node:assert/strict";
import test from "node:test";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { bindTaskSources, changeTaskScope, defaultTaskDraft, freezeTaskDraft, taskScopeProblems, validateTaskDraft } from "../../../../components/system/yichen.research_reader/frontend/task-draft.js";

test("free-text all is not an analysis scope; explicit chapter and block choices freeze exact source versions", () => {
  const sources = createDemoPackage().sources;
  sources[0]!.blocks[1]!.required = false;
  let draft = bindTaskSources(defaultTaskDraft(), sources);
  assert.deepEqual(draft.scope.detailBlockIds, []);
  assert.throws(() => freezeTaskDraft(draft, sources), /scope_unconfirmed/);
  draft = changeTaskScope(draft, sources, "overview", ["p1", "p2", "p3"], true);
  draft = changeTaskScope(draft, sources, "detail", ["p1", "p2"], true);
  draft = changeTaskScope(draft, sources, "gap", ["p2", "p3"], true);
  draft.priorKnowledge = ["基础代数", "", "基础代数", "图表阅读"];
  const frozen = freezeTaskDraft(draft, sources);
  assert.deepEqual(frozen.overviewBlockIds, ["p1", "p2", "p3"]);
  assert.deepEqual(frozen.detailBlockIds, ["p1", "p2"]); assert.deepEqual(frozen.allowedGapBlockIds, ["p2"]);
  assert.deepEqual(frozen.profile.priorKnowledge, ["基础代数", "图表阅读"]);
  assert.deepEqual(frozen.sourceVersions, sources.map(source => ({ sourceRef: source.id, version: source.version })));
  draft.scope.detailBlockIds.push("p3"); assert.deepEqual(frozen.detailBlockIds, ["p1", "p2"]);
  assert.throws(() => changeTaskScope(draft, sources, "detail", ["all"], true), /unknown_block/);
  assert.ok(taskScopeProblems({ ...draft, scope: { ...draft.scope, detailBlockIds: ["all"] } }, sources).length);
});

test("source replacement invalidates confirmed selections; removing a detail block also revokes its allowed gap", () => {
  const sources = createDemoPackage().sources;
  sources[0]!.blocks[0]!.required = false;
  let draft = bindTaskSources(defaultTaskDraft(), sources);
  draft = changeTaskScope(draft, sources, "detail", ["p1", "p2"], true);
  draft = changeTaskScope(draft, sources, "gap", ["p1"], true);
  draft = changeTaskScope(draft, sources, "detail", ["p1"], false);
  assert.deepEqual(draft.scope.allowedGapBlockIds, []);
  const replaced = sources.map(source => ({ ...source, version: "replacement-source-version" }));
  assert.deepEqual(bindTaskSources(draft, replaced).scope.detailBlockIds, []);
  assert.deepEqual(bindTaskSources(draft, []).scope.sourceVersions, []);
});

test("unreadable selected blocks require explicit gap confirmation and external-research intent never grants authority", () => {
  const sources = createDemoPackage().sources; sources[0]!.blocks[1]!.quality = "unreadable"; sources[0]!.blocks[1]!.required = false;
  let draft = bindTaskSources(defaultTaskDraft(), sources);
  draft = changeTaskScope(draft, sources, "overview", ["p1"], true);
  draft = changeTaskScope(draft, sources, "detail", ["p2"], true);
  assert.throws(() => freezeTaskDraft(draft, sources), /scope_unconfirmed/);
  draft = changeTaskScope(draft, sources, "gap", ["p2"], true);
  draft.externalResearch = true;
  assert.throws(() => freezeTaskDraft(draft, sources), /not_granted/);
  assert.equal(freezeTaskDraft(draft, sources, { externalResearch: true }).externalResearch, "host_granted");
  sources[0]!.blocks[1]!.required = true;
  assert.throws(() => freezeTaskDraft(draft, sources, { externalResearch: true }), /scope_unconfirmed/);
});

test("current task drafts stay closed and do not retain unpublished prototype aliases", () => {
  const draft = defaultTaskDraft();
  assert.deepEqual(validateTaskDraft(draft), draft);
  assert.throws(() => validateTaskDraft({ ...draft, legacyScopeNotes: null }), /invalid_draft/);
  assert.throws(() => validateTaskDraft({ ...draft, scope: { ...draft.scope, unknown: true } }), /invalid_draft/);
});
