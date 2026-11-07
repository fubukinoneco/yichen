import { readingAnswerSchema, readingQuestionSchema } from "./schema.js";
import { getRecordIndex, validatePackage, validateSchema } from "./validation.js";
import { createSession, maxRevealBoundary } from "./player.js";
import { getSemanticDependents, projectReadingPackage, referencedIds } from "./selectors.js";
import { validatePlayableGraph } from "./graph-validation.js";
import { canonicalReadingJson } from "./json.js";
import type { Condition, ContentBlock, FrozenQuestionContext, ReadingAnswer, ReadingPackage, ReadingProjection, ValidationIssue } from "./types.js";

function questionProjection(pkg: ReadingPackage, question: FrozenQuestionContext, sessionPackage = pkg): ReadingProjection {
  const session = { ...createSession(sessionPackage), worldId: question.worldId, routeId: question.routeId, revealBoundary: question.revealBoundary,
    choices: question.choices, readSceneIds: question.readSceneIds, attempts: question.attempts, sceneId: question.sceneId ?? "", slideId: question.slideId ?? "" };
  return projectReadingPackage(pkg, session);
}

export function projectReadingQuestionContext(pkg: ReadingPackage, question: FrozenQuestionContext): ReadingProjection {
  const allowed = new Set(question.authorisedBlockIds);
  const sources = pkg.sources.map(source => ({ ...source, blocks: source.blocks.filter(block => allowed.has(block.id)), spans: source.spans.filter(span => allowed.has(span.blockId)) }));
  return questionProjection({ ...pkg, sources }, question, pkg);
}

export function questionCorrectionNewIdPrefix(question: FrozenQuestionContext): string {
  const prefix = `${question.targetRef}.c.`;
  if (!/^[a-zA-Z][a-zA-Z0-9_.:-]*$/u.test(prefix) || prefix.length > 100) throw new Error("question_correction.invalid_target_identity");
  return prefix;
}

/** A partially projected container cannot overwrite its unseen children. */
export function questionCorrectionWritableIds(pkg: ReadingPackage, question: FrozenQuestionContext): Set<string> {
  const original = getRecordIndex(pkg), visible = getRecordIndex(projectReadingQuestionContext(pkg, question));
  return new Set([...visible.values()].filter(row => canonicalReadingJson(row.value) === canonicalReadingJson(original.get(row.id)?.value ?? null)).map(row => row.id));
}

export function validateQuestionCorrectionScope(candidate: NonNullable<ReadingAnswer["correctionCandidate"]>, question: FrozenQuestionContext, pkg: ReadingPackage): ValidationIssue[] {
  const blocked = (): ValidationIssue[] => [{ code: "answer.correction_scope_blocked", fieldRef: "correctionCandidate", message: "完整纠错超出本问题已授权的范围；需另行明确授权的问题。" }];
  if (canonicalReadingJson(candidate.package.sources) !== canonicalReadingJson(pkg.sources) || canonicalReadingJson(candidate.package.meta.sourceVersions) !== canonicalReadingJson(pkg.meta.sourceVersions)
    || canonicalReadingJson(candidate.package.meta.assets) !== canonicalReadingJson(pkg.meta.assets) || candidate.package.meta.mode !== pkg.meta.mode
    || canonicalReadingJson(candidate.package.meta.worlds.map(world => [world.id, world.kind])) !== canonicalReadingJson(pkg.meta.worlds.map(world => [world.id, world.kind]))) return blocked();
  const writable = questionCorrectionWritableIds(pkg, question), original = getRecordIndex(pkg), next = getRecordIndex(candidate.package);
  const visible = new Set(getRecordIndex(projectReadingQuestionContext(pkg, question)).keys());
  let prefix: string;
  try { prefix = questionCorrectionNewIdPrefix(question); } catch { return blocked(); }
  const owned = (id: string) => writable.has(id) || id.startsWith(prefix) && !original.has(id);
  const declared = [...candidate.changedRefs, ...candidate.updatedRefs, ...candidate.unchangedProofs.map(proof => proof.ref)];
  if (declared.some(id => !owned(id))) return blocked();
  const changed = [...new Set([...original.keys(), ...next.keys()])].filter(id => canonicalReadingJson(original.get(id)?.value ?? null) !== canonicalReadingJson(next.get(id)?.value ?? null));
  if (changed.some(id => !owned(id)) || getSemanticDependents(pkg, changed).some(id => !writable.has(id))) return blocked();
  for (const id of changed) {
    const row = next.get(id);
    if (row && (row.worldId !== null && row.worldId !== question.worldId || row.visibility && (row.visibility.minReveal > question.revealBoundary
      || row.visibility.routes.length > 0 && !row.visibility.routes.includes(question.routeId))
      || referencedIds(row.value).some(ref => !visible.has(ref) && !(ref.startsWith(prefix) && !original.has(ref))))) return blocked();
  }
  return [];
}

export function validateReadingCorrectionCandidate(candidate: NonNullable<ReadingAnswer["correctionCandidate"]>, question: FrozenQuestionContext, pkg: ReadingPackage): ValidationIssue[] {
  const scoped = validateQuestionCorrectionScope(candidate, question, pkg);
  if (scoped.length) return scoped;
  const issues: ValidationIssue[] = [];
  const add = (code: string, message: string) => issues.push({ code, fieldRef: "correctionCandidate", message });
  if (candidate.baselineRevision !== question.packageRevision || candidate.package.meta.id !== pkg.meta.id || candidate.package.meta.revision <= pkg.meta.revision || !validatePackage(candidate.package).valid) add("answer.correction_baseline", "修正候选必须是同包较新且通过校验的完整版本。");
  const covered = new Set([...candidate.updatedRefs, ...candidate.unchangedProofs.filter(proof => proof.reason.trim()).map(proof => proof.ref)]);
  if ([...candidate.changedRefs, ...getSemanticDependents(pkg, candidate.changedRefs)].some(id => !covered.has(id))) add("answer.correction_closure", "修正必须覆盖受影响的全部语义依赖或明确无需变化的依据。");
  const baselineRecords = getRecordIndex(pkg), nextRecords = getRecordIndex(candidate.package);
  const actualChanges = new Set([...new Set([...baselineRecords.keys(), ...nextRecords.keys()])].filter(id => canonicalReadingJson(baselineRecords.get(id)?.value ?? null) !== canonicalReadingJson(nextRecords.get(id)?.value ?? null)));
  if (!candidate.changedRefs.length || candidate.changedRefs.some(id => !actualChanges.has(id)) || [...actualChanges].some(id => !candidate.updatedRefs.includes(id))) add("answer.correction_changes", "实际改动必须进入更新清单，变更种子不能为空或指向未改记录。");
  if (getSemanticDependents(pkg, [...actualChanges]).some(id => !covered.has(id))) add("answer.correction_closure", "所有实际变化的语义依赖也必须完整覆盖，不能遗漏未声明为种子的变更。");
  const versionedKinds = new Set(["overview", "unit", "study", "knowledge", "relation", "evidence", "explanation", "checkpoint", "mode_detail", "cast", "scene", "beat", "choice", "slide", "note", "content", "objective", "option"]);
  if ([...actualChanges].some(id => { const old = baselineRecords.get(id), next = nextRecords.get(id); return old && next && versionedKinds.has(old.kind) && next.revision <= old.revision; })) add("answer.correction_revision", "改变的现有业务记录必须增加记录修订，不能保留旧语义依赖版本。");
  if (canonicalReadingJson(candidate.package.sources) !== canonicalReadingJson(pkg.sources) || canonicalReadingJson(candidate.package.meta.assets) !== canonicalReadingJson(pkg.meta.assets) || canonicalReadingJson(candidate.package.meta.sourceVersions) !== canonicalReadingJson(pkg.meta.sourceVersions) || candidate.package.meta.mode !== pkg.meta.mode || canonicalReadingJson(candidate.package.meta.worlds.map(world => [world.id, world.kind])) !== canonicalReadingJson(pkg.meta.worlds.map(world => [world.id, world.kind]))) add("answer.correction_scope", "修正候选不能暗换冻结来源、素材、模式或世界集合。");
  return issues;
}

export function validateReadingQuestion(input: unknown, pkg: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []): ValidationIssue[] {
  const issues = validateSchema(input, readingQuestionSchema);
  if (issues.length) return issues;
  const question = input as FrozenQuestionContext;
  const add = (code: string, fieldRef: string, message: string) => { if (issues.length < 200) issues.push({ code, fieldRef, message }); };
  if (!validatePackage(pkg).valid) return [{ code: "question.package", fieldRef: "packageId", message: "问题基线包未通过校验。" }];
  if (question.packageId !== pkg.meta.id || question.packageRevision !== pkg.meta.revision || !pkg.meta.worlds.some(world => world.id === question.worldId)) {
    return [{ code: "question.binding", fieldRef: "packageId", message: "问题必须绑定确切包版本与世界。" }];
  }
  if (question.revealBoundary > maxRevealBoundary(pkg) || !pkg.scenes.some(scene => scene.worldId === question.worldId && scene.routeId === question.routeId)) add("question.reveal_boundary", "revealBoundary", "问题必须使用当前包中的合法路线与披露边界。");
  const projection = questionProjection(pkg, question);
  const index = getRecordIndex(projection);
  const blocks = new Set(projection.sources.flatMap(source => source.blocks.map(block => block.id)));
  const allowed = new Set(question.authorisedBlockIds);
  if (!allowed.size || allowed.size !== question.authorisedBlockIds.length || question.authorisedBlockIds.some(id => !blocks.has(id))) add("question.source_scope", "authorisedBlockIds", "问题来源范围必须非空、唯一且不超过当前披露范围。");
  const allowedSources = projection.sources.filter(source => source.blocks.some(block => allowed.has(block.id)));
  if (question.sourceVersions.length !== allowedSources.length || new Set(question.sourceVersions.map(source => source.sourceRef)).size !== question.sourceVersions.length || question.sourceVersions.some(binding => !allowedSources.some(source => source.id === binding.sourceRef && source.version === binding.version))) add("question.source_version", "sourceVersions", "问题冻结来源版本必须精确覆盖授权来源。");
  const references = (ids: readonly string[], kinds: readonly string[], path: string) => {
    if (new Set(ids).size !== ids.length) add("question.duplicate", path, "问题引用不得重复。");
    for (const id of ids) { const record = index.get(id); if (!record || !kinds.includes(record.kind)) add("question.reference", path, "问题引用不存在、种类不匹配或尚未披露。"); }
  };
  references(question.selectedSpanRefs, ["span"], "selectedSpanRefs");
  for (const id of question.selectedSpanRefs) if (!projection.sources.some(source => source.spans.some(span => span.id === id && allowed.has(span.blockId)))) add("question.span_scope", "selectedSpanRefs", "选区必须位于问题实际授权块中。");
  references(question.knowledgeIds, ["knowledge"], "knowledgeIds"); references(question.evidenceIds, ["evidence"], "evidenceIds");
  const scopedIndex = getRecordIndex(projectReadingQuestionContext(pkg, question));
  if ([...question.knowledgeIds, ...question.evidenceIds].some(id => !scopedIndex.has(id))) add("question.context_scope", "knowledgeIds", "问题的研究上下文不能超出实际授权块。");
  if (question.unitId !== null) references([question.unitId], ["unit"], "unitId");
  if (question.sceneId !== null) references([question.sceneId], ["scene"], "sceneId");
  if (question.slideId !== null) references([question.slideId], ["slide"], "slideId");
  if (question.beatId !== null && !projection.scenes.some(scene => scene.id === question.sceneId && scene.beats.some(beat => beat.id === question.beatId))) add("question.beat", "beatId", "对白位置必须属于冻结场景。");
  const scene = projection.scenes.find(row => row.id === question.sceneId); const slide = projection.slides.find(row => row.id === question.slideId);
  if (question.presentation === "visual_novel" && (!scene || scene.unitId !== question.unitId || question.slideId !== null) || question.presentation === "courseware" && (!slide || slide.unitId !== question.unitId || question.sceneId !== null || question.beatId !== null)) add("question.presentation", "presentation", "问题位置必须对应发送时的呈现方式与单元。");
  if (question.presentation === "none" && (question.unitId !== null || question.sceneId !== null || question.beatId !== null || question.slideId !== null || question.choices.length || question.readSceneIds.length || question.attempts.length)) add("question.context_disabled", "presentation", "未附加当前位置时不得暗附游标或路线历史。");
  for (const choice of question.choices) if (choice.worldId !== question.worldId || !projection.choices.some(row => row.id === choice.choiceId && row.fromSceneId === choice.sceneId)) add("question.choice", "choices", "冻结选择必须属于同一世界且已披露。");
  references(question.readSceneIds, ["scene"], "readSceneIds");
  for (const attempt of question.attempts) {
    const checkpoint = projection.checkpoints.find(row => row.id === attempt.checkpointId);
    const expected = attempt.optionId === null ? "skipped" : checkpoint?.kind === "self_assessment" ? "self_assessed" : checkpoint?.correctOptionIds.includes(attempt.optionId) ? "correct" : "incorrect";
    if (!checkpoint || attempt.optionId !== null && !checkpoint.options.some(option => option.id === attempt.optionId) || attempt.outcome !== expected) add("question.attempt", "attempts", "问题只携带真实可解析的练习尝试，不伪造掌握结果。");
  }
  if (new Set(question.outputTargets).size !== question.outputTargets.length) add("question.outputs", "outputTargets", "输出目标不得重复。");
  if (new Set(question.selectedPriorAnswerRefs).size !== question.selectedPriorAnswerRefs.length || question.selectedPriorAnswerRefs.some(id => !priorAnswers.some(answer => answer.id === id && answer.packageId === question.packageId && answer.packageRevision === question.packageRevision && answer.worldId === question.worldId && answer.visibility.minReveal <= question.revealBoundary))) add("question.prior_answer", "selectedPriorAnswerRefs", "只能选择明确提供、同版本同世界且已披露的既有回答。");
  return issues;
}

export function validateReadingAnswer(input: unknown, question: FrozenQuestionContext, pkg: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []): ValidationIssue[] {
  const issues = validateSchema(input, readingAnswerSchema);
  if (issues.length) return issues;
  const questionIssues = validateReadingQuestion(question, pkg, priorAnswers);
  if (questionIssues.length) return questionIssues;
  const answer = input as ReadingAnswer;
  const add = (code: string, fieldRef: string, message: string) => { if (issues.length < 200) issues.push({ code, fieldRef, message }); };
  if (answer.questionRef !== question.requestRef || answer.targetRef !== question.targetRef || answer.packageId !== question.packageId || answer.packageRevision !== question.packageRevision || answer.worldId !== question.worldId) add("answer.binding", "questionRef", "回答必须回到原问题、原目标、原包版本和原世界。");
  if (answer.visibility.minReveal > question.revealBoundary || answer.visibility.routes.length && !answer.visibility.routes.includes(question.routeId)) add("answer.visibility", "visibility", "回答不能包含本问题未获准披露的内容。");
  const projection = projectReadingQuestionContext(pkg, question); const baseline = getRecordIndex(projection);
  const index = new Map(baseline);
  const allRows = [...answer.newEvidenceRows, ...answer.optionalSceneRows, ...answer.optionalChoiceRows, ...answer.optionalSlideRows, ...answer.optionalPresenterRows, ...answer.optionalReferenceRows];
  const seen = new Set<string>();
  const register = (id: string, kind: string, value: unknown, visibility = answer.visibility, revision = answer.revision) => {
    if (seen.has(id) || baseline.has(id)) add("answer.id_conflict", id, "回答或附加内容不得重复ID或覆盖基线记录。");
    seen.add(id); index.set(id, { id, kind, value, revision, worldId: answer.worldId, visibility, dependencies: [] });
  };
  register(answer.id, "answer", answer);
  for (const row of answer.newEvidenceRows) register(row.id, "evidence", row, row.visibility, row.revision);
  for (const row of answer.optionalSceneRows) { register(row.id, "scene", row, row.visibility, row.revision); for (const beat of row.beats) register(beat.id, "beat", beat, beat.visibility, beat.revision); }
  for (const row of answer.optionalChoiceRows) register(row.id, "choice", row, row.visibility, row.revision);
  for (const row of answer.optionalSlideRows) register(row.id, "slide", row, row.visibility, row.revision);
  for (const row of answer.optionalPresenterRows) register(row.id, "note", row, row.visibility, row.revision);
  for (const row of answer.optionalReferenceRows) register(row.id, "reference", row, row.visibility, row.revision);
  const bodies = [{ blocks: answer.answerBlocks, fieldRef: "answerBlocks", visibility: answer.visibility, revision: answer.revision },
    ...answer.optionalSceneRows.flatMap(scene => scene.beats.map(beat => ({ blocks: beat.body, fieldRef: beat.id, visibility: beat.visibility, revision: beat.revision }))),
    ...answer.optionalSlideRows.map(slide => ({ blocks: slide.body, fieldRef: slide.id, visibility: slide.visibility, revision: slide.revision })),
    ...answer.optionalPresenterRows.flatMap(note => [{ blocks: note.body, fieldRef: note.id, visibility: note.visibility, revision: note.revision }, { blocks: note.answer, fieldRef: note.id, visibility: note.visibility, revision: note.revision }])];
  for (const body of bodies) for (const block of body.blocks) register(block.id, "content", block, block.visibility, body.revision);
  const use = (id: string | null, kinds: readonly string[], path: string, minReveal = answer.visibility.minReveal, routes = answer.visibility.routes) => {
    if (id === null) return;
    const record = index.get(id);
    if (!record || !kinds.includes(record.kind)) add("answer.reference", path, "回答引用不存在、种类不匹配或未获准披露。");
    else if (record.visibility && record.visibility.minReveal > minReveal) add("answer.early_reference", path, "回答记录不能比其引用依据更早披露。");
    else if (record.visibility?.routes.length && (!routes.length || routes.some(route => !record.visibility?.routes.includes(route)))) add("answer.route_reference", path, "回答引用不能超出其依据的路线范围。");
  };
  const body = (blocks: readonly ContentBlock[], path: string, minReveal = answer.visibility.minReveal) => {
    for (const block of blocks) {
      if (block.visibility.minReveal < minReveal || block.visibility.minReveal > question.revealBoundary || block.visibility.routes.length && !block.visibility.routes.includes(question.routeId)) add("answer.block_visibility", path, "回答内容块必须继承上下文披露范围。");
      for (const dependency of block.semanticDependencies) { use(dependency.ref, ["answer", "knowledge", "evidence", "study", "explanation", "mode_detail", "content"], path, block.visibility.minReveal, block.visibility.routes); if (index.get(dependency.ref)?.revision !== dependency.revision) add("answer.dependency", path, "回答依赖版本已变化。"); }
      if (block.kind === "quote") { use(block.spanRef, ["span"], path, block.visibility.minReveal); const span = projection.sources.flatMap(source => source.spans).find(row => row.id === block.spanRef); if (span?.exactQuote !== block.exactText) add("answer.quote", path, "回答摘录必须逐字匹配冻结片段。"); }
      if (block.kind === "figure") { use(block.assetRef, ["asset"], path, block.visibility.minReveal); use(block.sourceSpanRef, ["span"], path, block.visibility.minReveal); }
      if (block.kind === "text") for (const id of block.knowledgeIds) use(id, ["knowledge"], path, block.visibility.minReveal);
      if (block.kind === "formula") for (const id of block.symbolIds) use(id, ["knowledge"], path, block.visibility.minReveal);
      const evidenceIds = "evidenceIds" in block ? block.evidenceIds : block.kind === "worked_steps" ? block.steps.flatMap(step => step.evidenceIds) : [];
      for (const id of evidenceIds) use(id, ["evidence"], path, block.visibility.minReveal);
      if (block.kind === "table" && (!block.columns.length || block.units.length !== block.columns.length || block.rows.some(row => row.length !== block.columns.length))) add("answer.table", path, "回答表格的表头、单位和行列数必须相符。");
      if (block.kind === "comparison" && (!block.conditions.length || !block.dimensions.length || block.items.length < 2 || block.items.some(item => !pkg.meta.worlds.some(world => world.id === item.worldId) || item.values.length !== block.dimensions.length))) add("answer.comparison", path, "比较需明确条件、维度、世界和对应值。");
      if (block.kind === "worked_steps" && !block.steps.length) add("answer.steps", path, "例题不能只有空步骤列表。");
    }
  };
  body(answer.answerBlocks, "answerBlocks");
  for (const dependency of answer.semanticDependencies) { use(dependency.ref, ["knowledge", "evidence", "study", "explanation", "mode_detail", "content"], "semanticDependencies"); if (index.get(dependency.ref)?.revision !== dependency.revision) add("answer.dependency", "semanticDependencies", "回答依赖版本已变化。"); }
  for (const id of answer.knowledgeRefs) use(id, ["knowledge"], "knowledgeRefs");
  for (const id of answer.relatedUnitIds) use(id, ["unit"], "relatedUnitIds");
  const allowedBlocks = new Set(question.authorisedBlockIds);
  for (const evidence of answer.newEvidenceRows) {
    use(evidence.targetRef, ["answer", "content", "knowledge", "study", "mode_detail", "relation", "explanation"], evidence.id, evidence.visibility.minReveal);
    const source = projection.sources.find(row => row.id === evidence.sourceRef);
    if (!source || !question.sourceVersions.some(binding => binding.sourceRef === source.id && binding.version === source.version)) add("answer.evidence_source", evidence.id, "回答证据来源必须属于原问题冻结版本。");
    const spans = evidence.spanRefs.map(id => source?.spans.find(span => span.id === id));
    if (!spans.length && !evidence.assetRefs.length || spans.some(span => !span || !allowedBlocks.has(span.blockId))) add("answer.evidence_scope", evidence.id, "回答证据必须定位到本问题授权的真实片段或素材。");
    if (evidence.shortQuote && !spans.some(span => span?.exactQuote.includes(evidence.shortQuote))) add("answer.evidence_quote", evidence.id, "证据短引文必须逐字出现在原片段。");
    for (const id of evidence.assetRefs) use(id, ["asset"], evidence.id, evidence.visibility.minReveal);
    if (["unresolved", "abstract_checked", "metadata_checked"].includes(evidence.checkLevel) && !evidence.limitations.some(value => value.trim())) add("answer.evidence_limits", evidence.id, "未充分读取的证据必须如实说明限制。");
  }
  for (const row of [...allRows, ...answer.optionalSceneRows.flatMap(scene => scene.beats)]) {
    if (row.worldId !== question.worldId || row.visibility.minReveal > question.revealBoundary || row.visibility.minReveal < answer.visibility.minReveal || row.visibility.routes.length && !row.visibility.routes.includes(question.routeId)) add("answer.supplement_scope", row.id, "附加内容不能跨世界或超出问题披露范围。");
    for (const dependency of row.semanticDependencies) { use(dependency.ref, ["answer", "overview", "unit", "study", "knowledge", "relation", "evidence", "explanation", "checkpoint", "mode_detail", "scene", "beat", "choice", "slide", "note", "content", "reference"], row.id, row.visibility.minReveal, row.visibility.routes); if (index.get(dependency.ref)?.revision !== dependency.revision) add("answer.dependency", row.id, "附加内容的语义依赖版本不匹配。"); }
  }
  const checkCondition = (condition: Condition, path: string, depth = 0): void => {
    if (depth > 8) { add("answer.condition_depth", path, "条件嵌套最多八层。"); return; }
    if (condition.kind === "visited") use(condition.sceneId, ["scene"], path);
    if (condition.kind === "chosen") use(condition.choiceId, ["choice"], path);
    if (condition.kind === "answer_is") { use(condition.checkpointId, ["checkpoint"], path); const checkpoint = projection.checkpoints.find(row => row.id === condition.checkpointId); if (!checkpoint?.options.some(option => option.id === condition.optionId)) add("answer.condition_option", path, "条件选项必须属于指定检查点。"); }
    if (condition.kind === "all" || condition.kind === "any") for (const child of condition.conditions) checkCondition(child, path, depth + 1);
    if (condition.kind === "not") checkCondition(condition.condition, path, depth + 1);
  };
  for (const scene of answer.optionalSceneRows) {
    use(scene.unitId, ["unit"], scene.id); use(scene.nextSceneId, ["scene"], scene.id); use(scene.returnSceneId, ["scene"], scene.id);
    use(scene.checkpointId, ["checkpoint"], scene.id); checkCondition(scene.entryCondition, scene.id);
    for (const id of scene.assetRefs) use(id, ["asset"], scene.id);
    for (const id of scene.focusRefs) use(id, ["knowledge", "study", "explanation", "evidence", "mode_detail"], scene.id);
    if (scene.ending === "complete" && (scene.nextSceneId || scene.returnSceneId || scene.choiceGroupId) || scene.nextSceneId && scene.returnSceneId || scene.ending === "branch_end" && !scene.returnSceneId || !scene.ending && !scene.nextSceneId && !scene.returnSceneId && !scene.choiceGroupId) add("answer.scene_edges", scene.id, "旁支必须有互斥后继、明确返回或完整结尾。");
    if (scene.choiceGroupId && (scene.nextSceneId || !answer.optionalChoiceRows.some(choice => choice.fromSceneId === scene.id && choice.groupId === scene.choiceGroupId))) add("answer.choice_group", scene.id, "旁支选择组必须有本次预写选项且不同时自动前进。");
    for (const beat of scene.beats) {
      use(beat.speakerId, ["cast"], beat.id); body(beat.body, beat.id, beat.visibility.minReveal);
      for (const id of beat.knowledgeIds) use(id, ["knowledge"], beat.id); for (const id of beat.evidenceIds) use(id, ["evidence"], beat.id);
      if (beat.visibility.minReveal < scene.visibility.minReveal || !beat.body.length || !beat.nonFactual && (!beat.semanticDependencies.length || !beat.knowledgeIds.length)) add("answer.beat", beat.id, "对白需内容、同一披露范围及事实性内容的版本化研究依据。");
    }
    if (!scene.beats.length) add("answer.scene_empty", scene.id, "回答旁支场景不能为空。");
  }
  for (const choice of answer.optionalChoiceRows) {
    use(choice.fromSceneId, ["scene"], choice.id); use(choice.targetSceneId, ["scene"], choice.id); use(choice.returnSceneId, ["scene"], choice.id); checkCondition(choice.condition, choice.id);
    const from = answer.optionalSceneRows.find(scene => scene.id === choice.fromSceneId);
    if (!from || from.choiceGroupId !== choice.groupId || !choice.label.trim() || !choice.intent.trim()) add("answer.choice_origin", choice.id, "附加选择属于附加场景，不能改写基线的选择组。");
    for (const id of choice.evidenceIds) use(id, ["evidence"], choice.id);
    for (const effect of choice.effects) {
      if (effect.kind === "record_choice" && effect.choiceId !== choice.id || effect.kind === "mark_read" && effect.sceneId !== choice.fromSceneId) add("answer.choice_effect", choice.id, "选择不能冒记其他选择或未读场景。");
      if (effect.kind === "focus_unit") use(effect.unitId, ["unit"], choice.id);
    }
  }
  for (const slide of answer.optionalSlideRows) {
    use(slide.unitId, ["unit"], slide.id); use(slide.objectiveId, ["objective"], slide.id); use(slide.returnSlideId, ["slide"], slide.id); body(slide.body, slide.id, slide.visibility.minReveal);
    for (const id of slide.branchTargetSlideIds) use(id, ["slide"], slide.id); for (const id of slide.referenceIds) use(id, ["reference"], slide.id); for (const id of slide.evidenceIds) use(id, ["evidence"], slide.id);
    if (!slide.body.length || !slide.semanticDependencies.length) add("answer.slide", slide.id, "补充课件需实质内容和版本化研究依据。");
    if (answer.optionalPresenterRows.filter(note => note.slideId === slide.id).length !== 1) add("answer.presenter", slide.id, "每页补充课件必须有恰好一份讲者备注。");
  }
  for (const note of answer.optionalPresenterRows) {
    const slide = answer.optionalSlideRows.find(slide => slide.id === note.slideId);
    if (!slide) add("answer.presenter_slide", note.id, "附加备注只能指向本回答的附加页。");
    body(note.body, note.id, note.visibility.minReveal); body(note.answer, note.id, note.visibility.minReveal);
    for (const id of note.explanationRefs) use(id, ["explanation"], note.id); use(note.checkpointId, ["checkpoint"], note.id);
    if (!note.body.length || !note.semanticDependencies.length || note.revealSteps.some(step => step.some(id => !slide?.body.some(block => block.id === id)))) add("answer.presenter", note.id, "备注需内容、依赖，揭示步骤只引用本页块。");
  }
  for (const reference of answer.optionalReferenceRows) {
    if (reference.canonicalUrl && !/^https?:\/\/[^\s]+$/u.test(reference.canonicalUrl)) add("answer.reference_url", reference.id, "文献链接只接收HTTP(S)，不执行其他协议。");
    if (reference.checkLevel === "fulltext_checked" && reference.accessStatus !== "available" || reference.checkLevel !== "fulltext_checked" && !reference.limitations.some(value => value.trim())) add("answer.reference_check", reference.id, "文献必须如实区分核对层级与获取范围。");
    use(reference.sourceRef, ["source"], reference.id); for (const id of reference.relatedUnitIds) use(id, ["unit"], reference.id);
  }
  if (answer.optionalSceneRows.length) { if (!answer.sceneEntryId || !answer.optionalSceneRows.some(scene => scene.id === answer.sceneEntryId)) add("answer.scene_entry", "sceneEntryId", "旁支必须有明确的附加场景入口。"); }
  else if (answer.sceneEntryId || answer.optionalChoiceRows.length) add("answer.scene_entry", "sceneEntryId", "没有场景的回答不能留下旁支入口或选择。");
  if (answer.optionalSlideRows.length) { if (!answer.slideEntryId || !answer.optionalSlideRows.some(slide => slide.id === answer.slideEntryId)) add("answer.slide_entry", "slideEntryId", "补充课件必须有明确的入口页。"); }
  else if (answer.slideEntryId || answer.optionalPresenterRows.length) add("answer.slide_entry", "slideEntryId", "没有附加页时不能留下入口或讲者备注。");
  const missingOutput = question.outputTargets.includes("interactive_branch") && !answer.optionalSceneRows.length || question.outputTargets.includes("slides") && !answer.optionalSlideRows.length || question.outputTargets.includes("references") && !answer.optionalReferenceRows.length || question.outputTargets.includes("correction") && !answer.correctionCandidate;
  if (missingOutput && (answer.completionLevel !== "incomplete" || !answer.unresolvedPoints.some(point => point.trim()))) add("answer.missing_output", "completionLevel", "所要求附加目标缺失时不能声称完成，必须保留明确缺口。");
  if (answer.correctionProposal) for (const change of answer.correctionProposal.changes) { use(change.recordRef, ["knowledge", "study", "relation", "explanation", "mode_detail", "content", "scene", "beat", "slide", "note", "checkpoint"], "correctionProposal"); for (const id of change.evidenceIds) use(id, ["evidence"], "correctionProposal"); }
  if (answer.correctionCandidate) issues.push(...validateReadingCorrectionCandidate(answer.correctionCandidate, question, pkg));
  if (!issues.length && answer.sceneEntryId && answer.optionalSceneRows.length) {
    const world = pkg.meta.worlds.find(world => world.id === question.worldId)!;
    // Read-only adaptation of Q02 blocks to the existing research projection; no baseline write.
    const presentation: ReadingPackage = { ...pkg, meta: { ...pkg.meta, worlds: [{ ...world, entrySceneId: answer.sceneEntryId }] },
      explanations: [...pkg.explanations, { id: answer.id, revision: answer.revision, worldId: answer.worldId, visibility: answer.visibility, semanticDependencies: answer.semanticDependencies,
        unitId: answer.relatedUnitIds[0] ?? question.unitId ?? pkg.units[0]!.id, knowledgeIds: answer.knowledgeRefs, purpose: "recap", audienceLevel: question.profile.level, depth: question.depth, title: "问题回答", body: answer.answerBlocks, misconceptionIds: [], analogyBoundary: null, evidenceIds: answer.newEvidenceRows.map(row => row.id) }],
      evidence: [...pkg.evidence, ...answer.newEvidenceRows], scenes: [...pkg.scenes, ...answer.optionalSceneRows], choices: [...pkg.choices, ...answer.optionalChoiceRows],
      slides: [...pkg.slides, ...answer.optionalSlideRows], notes: [...pkg.notes, ...answer.optionalPresenterRows], references: [...pkg.references, ...answer.optionalReferenceRows] };
    const initialSession = { ...createSession(pkg), worldId: question.worldId, routeId: question.routeId, revealBoundary: question.revealBoundary,
      choices: question.choices, readSceneIds: question.readSceneIds, attempts: question.attempts };
    for (const issue of validatePlayableGraph(presentation, undefined, { initialSession, maximumRevealBoundary: question.revealBoundary, requiredUnitIds: new Set(), ignoreUnreachableSceneIds: new Set(pkg.scenes.map(scene => scene.id)) }).issues) add(`answer.${issue.code}`, issue.fieldRef, issue.message);
  }
  return issues;
}

export function parseReadingAnswer(input: unknown, question: FrozenQuestionContext, pkg: ReadingPackage, priorAnswers: readonly ReadingAnswer[] = []): ReadingAnswer {
  const issues = validateReadingAnswer(input, question, pkg, priorAnswers);
  if (issues.length) throw new Error(`reading_answer_invalid:${issues[0]!.code}`);
  return structuredClone(input as ReadingAnswer);
}
