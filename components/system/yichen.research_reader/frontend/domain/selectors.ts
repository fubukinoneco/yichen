import type {
  Condition, ContentBlock, PlayerView, ReadingPackage, ReadingProjection, ReadingSession,
  RecordBase, SlideView, SourceBlock, SourceSnapshot, SourceSpan, Visibility,
} from "./types.js";
import { allContentBlocks, getRecordIndex, isPlainObject, type RecordInfo } from "./records.js";

export interface Backlink { kind: string; id: string; label: string; worldId: string }
export interface ResolvedSpan { source: SourceSnapshot; block: SourceBlock; span: SourceSpan; text: string }

export function resolveSourceSpan(pkg: ReadingPackage, spanRef: string): ResolvedSpan | null {
  for (const source of pkg.sources) {
    const span = source.spans.find((item) => item.id === spanRef);
    if (!span || span.sourceRef !== source.id || span.sourceVersion !== source.version) continue;
    const block = source.blocks.find((item) => item.id === span.blockId);
    if (!block) return null;
    const codepoints = Array.from(block.text);
    const text = codepoints.slice(span.start, span.end).join("");
    if (!Number.isInteger(span.start) || !Number.isInteger(span.end) || span.start < 0 || span.end <= span.start || span.end > codepoints.length || text !== span.exactQuote) return null;
    if (!codepoints.slice(0, span.start).join("").endsWith(span.prefix) || !codepoints.slice(span.end).join("").startsWith(span.suffix)) return null;
    return { source, block, span, text };
  }
  return null;
}

export function visibilityAllows(visibility: Visibility, session: ReadingSession): boolean {
  return Number.isInteger(session.revealBoundary) && visibility.minReveal <= session.revealBoundary && (!visibility.routes.length || visibility.routes.includes(session.routeId));
}

export function conditionMatches(condition: Condition, session: ReadingSession, depth = 0): boolean {
  if (depth > 8) return false;
  switch (condition.kind) {
    case "always": return true;
    case "visited": return session.readSceneIds.includes(condition.sceneId);
    case "chosen": return session.choices.some((choice) => choice.choiceId === condition.choiceId);
    case "answer_is": return session.attempts.slice().reverse().find((attempt) => attempt.checkpointId === condition.checkpointId)?.optionId === condition.optionId;
    case "spoiler_reached": return session.revealBoundary >= condition.boundary;
    case "all": return condition.conditions.every((child) => conditionMatches(child, session, depth + 1));
    case "any": return condition.conditions.some((child) => conditionMatches(child, session, depth + 1));
    case "not": return !conditionMatches(condition.condition, session, depth + 1);
  }
}

export function referencedIds(value: unknown): string[] {
  const refs = new Set<string>();
  const scalar = new Set(["ref", "sourceRef", "spanRef", "blockId", "fromRef", "toRef", "targetRef", "unitId", "sceneId", "slideId", "speakerId", "parentStudyId", "explanationRef", "correctiveExplanationRef", "divergenceRef", "fromSceneId", "targetSceneId", "nextSceneId", "returnSceneId", "returnSlideId", "checkpointId", "sourceSpanRef", "assetRef", "entrySceneId", "choiceId", "optionId", "objectiveId", "sourceObjectRef", "earlierRef", "laterRef", "intuitionRef", "exampleRef", "guidedPracticeRef", "independentPracticeRef", "transferRef", "analogyRef", "transferQuestionRef", "characterId", "eventId", "eventOrFactId", "knownSinceRef", "narratorRef", "firstSeenRef", "resolutionRef", "divergenceEventId", "endingSceneId"]);
  const visit = (input: unknown): void => {
    if (!input || typeof input !== "object") return;
    if (Array.isArray(input)) { for (const item of input) visit(item); return; }
    for (const [key, item] of Object.entries(input)) {
      if (typeof item === "string" && scalar.has(key)) refs.add(item);
      else if (Array.isArray(item) && (key.endsWith("Ids") || key.endsWith("Refs") || key === "mainRoute")) { for (const ref of item) if (typeof ref === "string") refs.add(ref); }
      else if (typeof item === "object" && item !== null) visit(item);
    }
  };
  visit(value);
  return [...refs];
}

export function getSemanticDependents(pkg: ReadingPackage, refs: readonly string[]): string[] {
  const index = getRecordIndex(pkg);
  const reverse = new Map<string, Set<string>>();
  const add = (from: string, to: string) => { if (from !== to) { const set = reverse.get(from) ?? new Set<string>(); set.add(to); reverse.set(from, set); } };
  for (const row of index.values()) {
    for (const dependency of row.dependencies) add(dependency.ref, row.id);
    if (["evidence", "relation", "study", "knowledge", "explanation", "unit", "mode_detail", "checkpoint", "content"].includes(row.kind)) for (const ref of referencedIds(row.value)) if (index.has(ref)) add(ref, row.id);
  }
  for (const { block, owner } of allContentBlocks(pkg)) add(block.id, owner.id);
  for (const scene of pkg.scenes) for (const beat of scene.beats) add(beat.id, scene.id);
  const seen = new Set(refs); const queue = [...refs]; const result: string[] = [];
  while (queue.length) {
    const ref = queue.shift()!;
    for (const dependent of reverse.get(ref) ?? []) if (!seen.has(dependent)) { seen.add(dependent); result.push(dependent); queue.push(dependent); }
  }
  return result.sort();
}

function labelFor(row: RecordInfo): string {
  if (isPlainObject(row.value)) {
    for (const key of ["title", "label", "displayName", "questionAnswered", "supportsWhat", "statement", "text"]) {
      const value = new Map(Object.entries(row.value)).get(key);
      if (typeof value === "string" && value.trim()) return Array.from(value).slice(0, 64).join("");
    }
  }
  return row.kind === "scene" ? "剧情场景" : row.kind === "beat" ? "对白节拍" : row.kind === "note" ? "讲者备注" : row.id;
}

export function getBacklinks(pkg: ReadingPackage, ref: string, session?: ReadingSession): Backlink[] {
  const projected = session ? projectReadingPackage(pkg, session) : pkg;
  const index = getRecordIndex(projected);
  if (!index.has(ref)) return [];
  const reverse = new Map<string, Set<string>>();
  for (const row of index.values()) for (const id of referencedIds(row.value)) {
    if (id === row.id) continue;
    const set = reverse.get(id) ?? new Set<string>(); set.add(row.id); reverse.set(id, set);
  }
  const visited = new Set([ref]); const queue = [ref]; const result: Backlink[] = [];
  while (queue.length && result.length < 300) {
    const current = queue.shift()!;
    for (const id of reverse.get(current) ?? []) {
      if (visited.has(id)) continue;
      visited.add(id); queue.push(id);
      const row = index.get(id);
      if (row && !["content", "option", "objective", "world", "source"].includes(row.kind)) result.push({ id, kind: row.kind, label: labelFor(row), worldId: row.worldId ?? session?.worldId ?? "source" });
    }
  }
  return result.sort((left, right) => left.kind.localeCompare(right.kind, "en") || left.id.localeCompare(right.id, "en"));
}

/** All visible surfaces, including source search, use this one projection. */
export function projectReadingPackage(pkg: ReadingPackage, session: ReadingSession): ReadingProjection {
  const currentWorld = pkg.meta.worlds.find((world) => world.id === session.worldId);
  const index = getRecordIndex(pkg);
  const restrictedNovel = pkg.meta.mode === "novel" && [...index.values()].some((row) => row.visibility && row.visibility.minReveal > session.revealBoundary);
  const allowed = new Set<string>();
  if (currentWorld && session.packageId === pkg.meta.id && session.packageRevision === pkg.meta.revision) {
    for (const row of index.values()) if ((!row.worldId || row.worldId === session.worldId) && (!row.visibility || visibilityAllows(row.visibility, session))) allowed.add(row.id);
  }
  const has = (id: string) => allowed.has(id);
  const conditionVisible = (condition: Condition, depth = 0): boolean => {
    if (depth > 8) return false;
    if (condition.kind === "visited") return has(condition.sceneId);
    if (condition.kind === "chosen") return has(condition.choiceId);
    if (condition.kind === "answer_is") return has(condition.checkpointId) && has(condition.optionId);
    if (condition.kind === "all" || condition.kind === "any") return condition.conditions.every((child) => conditionVisible(child, depth + 1));
    if (condition.kind === "not") return conditionVisible(condition.condition, depth + 1);
    return true;
  };
  let changed = true;
  while (changed) {
    changed = false;
    const remove = (id: string) => { if (allowed.delete(id)) changed = true; };
    for (const row of index.values()) if (has(row.id) && row.dependencies.some((dependency) => !has(dependency.ref))) remove(row.id);
    for (const source of pkg.sources) for (const span of source.spans) if (has(span.id) && (!has(span.blockId) || !resolveSourceSpan(pkg, span.id))) remove(span.id);
    for (const evidence of pkg.evidence) if (has(evidence.id) && (!has(evidence.targetRef) || evidence.spanRefs.some((id) => !has(id)))) remove(evidence.id);
    for (const relation of pkg.relations) if (has(relation.id) && (!has(relation.fromRef) || !has(relation.toRef) || relation.evidenceIds.some((id) => !has(id)))) remove(relation.id);
    for (const study of pkg.studies) if (has(study.id) && study.sourceSpanRefs.some((id) => !has(id))) remove(study.id);
    for (const unit of pkg.units) if (has(unit.id) && (unit.sourceBlockIds.some((id) => !has(id)) || unit.knowledgeIds.some((id) => !has(id)))) remove(unit.id);
    for (const knowledge of pkg.knowledge) if (has(knowledge.id) && knowledge.evidenceIds.some((id) => !has(id))) remove(knowledge.id);
    for (const explanation of pkg.explanations) if (has(explanation.id) && (!has(explanation.unitId) || explanation.knowledgeIds.some((id) => !has(id)))) remove(explanation.id);
    for (const scene of pkg.scenes) if (has(scene.id) && (!has(scene.unitId) || !conditionVisible(scene.entryCondition))) remove(scene.id);
    for (const choice of pkg.choices) if (has(choice.id) && (!has(choice.fromSceneId) || !has(choice.targetSceneId) || choice.evidenceIds.some((id) => !has(id)) || !conditionVisible(choice.condition) || choice.effects.some((effect) => effect.kind === "focus_unit" ? !has(effect.unitId) : effect.kind === "mark_read" ? !has(effect.sceneId) : !has(effect.choiceId)))) remove(choice.id);
    for (const slide of pkg.slides) if (has(slide.id) && !has(slide.unitId)) remove(slide.id);
    for (const note of pkg.notes) if (has(note.id) && !has(note.slideId)) remove(note.id);
    for (const checkpoint of pkg.checkpoints) if (has(checkpoint.id) && !has(checkpoint.unitId)) remove(checkpoint.id);
    for (const detail of pkg.modeDetails) if (has(detail.id) && (detail.unitIds.some((id) => !has(id)) || detail.knowledgeIds.some((id) => !has(id)) || referencedIds(detail.analysis).some(id => index.has(id) && !has(id)))) remove(detail.id);
    for (const { block } of allContentBlocks(pkg)) {
      const refs = block.kind === "quote" ? [block.spanRef] : block.kind === "figure" ? [block.assetRef, block.sourceSpanRef] : block.kind === "text" ? [...block.knowledgeIds, ...block.evidenceIds] : "evidenceIds" in block ? block.evidenceIds : block.steps.flatMap((step) => step.evidenceIds);
      if (has(block.id) && refs.some((id) => !has(id))) remove(block.id);
    }
  }
  const ids = (refs: string[]) => refs.filter(has);
  const rows = <T extends { id: string }>(items: T[]): T[] => items.filter((item) => has(item.id));
  const base = <T extends RecordBase>(row: T): T => ({ ...row, semanticDependencies: row.semanticDependencies.filter((dependency) => has(dependency.ref)) });
  const blocks = (body: ContentBlock[]): ContentBlock[] => rows(body).map((block) => ({ ...block, semanticDependencies: block.semanticDependencies.filter((dependency) => has(dependency.ref)) }));
  const overview = has(pkg.meta.overview.id) ? {
    ...base(pkg.meta.overview), mainRoute: ids(pkg.meta.overview.mainRoute), objectives: pkg.meta.overview.objectives.filter((objective) => has(objective.id)),
  } : {
    ...pkg.meta.overview, worldId: session.worldId, visibility: { minReveal: 0, placeholderTitle: "总纲随阅读进度披露", routes: [] }, semanticDependencies: [],
    centralQuestion: "总纲随阅读进度披露", centralAnswer: "", spine: [], objectives: [], mainRoute: [], coverageStatement: "仅显示当前获准披露的材料；隐藏内容不计为已读。", openQuestions: [],
  };
  const result: ReadingProjection = {
    meta: { ...pkg.meta, title: restrictedNovel ? "小说导读 · 已披露范围" : pkg.meta.title, description: restrictedNovel ? (pkg.meta.synthetic ? "自编合成演示。只显示当前获准披露的记录。" : "只显示当前获准披露的记录。") : pkg.meta.description,
      overview, worlds: currentWorld ? [{ ...currentWorld, title: restrictedNovel ? currentWorld.kind === "adaptation" ? "假设改编世界" : "原作世界" : currentWorld.title, entrySceneId: has(currentWorld.entrySceneId) ? currentWorld.entrySceneId : "" }] : [],
      assets: pkg.meta.assets.filter((asset) => has(asset.id) && (!asset.sourceSpanRef || has(asset.sourceSpanRef))),
      detailBlockIds: ids(pkg.meta.detailBlockIds), overviewBlockIds: ids(pkg.meta.overviewBlockIds), allowedGapBlockIds: ids(pkg.meta.allowedGapBlockIds),
      sourceVersions: pkg.meta.sourceVersions.filter((binding) => pkg.sources.some((source) => source.id === binding.sourceRef && source.blocks.some((block) => has(block.id)))),
    },
    sources: pkg.sources.map((source) => ({ ...source, title: restrictedNovel ? "来源文本（当前披露范围）" : source.title, blocks: rows(source.blocks), spans: rows(source.spans) })).filter((source) => source.blocks.length > 0),
    units: rows(pkg.units).map((row) => ({ ...base(row), sourceBlockIds: ids(row.sourceBlockIds), studyIds: ids(row.studyIds), knowledgeIds: ids(row.knowledgeIds) })),
    studies: rows(pkg.studies).map((row) => ({ ...base(row), parentStudyId: row.parentStudyId && has(row.parentStudyId) ? row.parentStudyId : null, sourceSpanRefs: ids(row.sourceSpanRefs), unitIds: ids(row.unitIds), explanationRef: row.explanationRef && has(row.explanationRef) ? row.explanationRef : null, relationIds: ids(row.relationIds), knowledgeIds: ids(row.knowledgeIds), evidenceIds: ids(row.evidenceIds) })),
    knowledge: rows(pkg.knowledge).map((row) => ({ ...base(row), body: blocks(row.body), evidenceIds: ids(row.evidenceIds), prerequisiteIds: ids(row.prerequisiteIds), unitIds: ids(row.unitIds) })),
    relations: rows(pkg.relations).map((row) => ({ ...base(row), evidenceIds: ids(row.evidenceIds) })),
    evidence: rows(pkg.evidence).map((row) => ({ ...base(row), spanRefs: ids(row.spanRefs), assetRefs: ids(row.assetRefs) })),
    explanations: rows(pkg.explanations).map((row) => ({ ...base(row), body: blocks(row.body), knowledgeIds: ids(row.knowledgeIds), misconceptionIds: ids(row.misconceptionIds), evidenceIds: ids(row.evidenceIds) })),
    checkpoints: rows(pkg.checkpoints).map((row) => ({ ...base(row), question: blocks(row.question), hints: blocks(row.hints), solution: blocks(row.solution), options: row.options.filter((option) => has(option.id) && has(option.explanationRef)).map((option) => ({ ...option, feedback: blocks(option.feedback) })), remediationUnitIds: ids(row.remediationUnitIds), evidenceIds: ids(row.evidenceIds) })),
    references: rows(pkg.references).map((row) => ({ ...base(row), relatedUnitIds: ids(row.relatedUnitIds) })),
    modeDetails: rows(pkg.modeDetails).map((row) => ({ ...base(row), body: blocks(row.body), unitIds: ids(row.unitIds), knowledgeIds: ids(row.knowledgeIds), evidenceIds: ids(row.evidenceIds), correctiveExplanationRef: row.correctiveExplanationRef && has(row.correctiveExplanationRef) ? row.correctiveExplanationRef : null, divergenceRef: row.divergenceRef && has(row.divergenceRef) ? row.divergenceRef : null })),
    cast: rows(pkg.cast).map((row) => ({ ...base(row), assetRefs: ids(row.assetRefs) })),
    scenes: rows(pkg.scenes).map((row) => ({ ...base(row), assetRefs: ids(row.assetRefs), beats: rows(row.beats).map((beat) => ({ ...base(beat), body: blocks(beat.body), speakerId: beat.speakerId && has(beat.speakerId) ? beat.speakerId : null, knowledgeIds: ids(beat.knowledgeIds), evidenceIds: ids(beat.evidenceIds) })), focusRefs: ids(row.focusRefs), nextSceneId: row.nextSceneId && has(row.nextSceneId) ? row.nextSceneId : null, returnSceneId: row.returnSceneId && has(row.returnSceneId) ? row.returnSceneId : null, checkpointId: row.checkpointId && has(row.checkpointId) ? row.checkpointId : null })),
    choices: rows(pkg.choices).map((row) => ({ ...base(row), returnSceneId: row.returnSceneId && has(row.returnSceneId) ? row.returnSceneId : null, evidenceIds: ids(row.evidenceIds) })),
    slides: rows(pkg.slides).map((row) => ({ ...base(row), body: blocks(row.body), evidenceIds: ids(row.evidenceIds), referenceIds: ids(row.referenceIds), branchTargetSlideIds: ids(row.branchTargetSlideIds), returnSlideId: row.returnSlideId && has(row.returnSlideId) ? row.returnSlideId : null })),
    notes: rows(pkg.notes).map((row) => ({ ...base(row), body: blocks(row.body), answer: blocks(row.answer), explanationRefs: ids(row.explanationRefs), checkpointId: row.checkpointId && has(row.checkpointId) ? row.checkpointId : null, revealSteps: row.revealSteps.map((step) => ids(step)).filter((step) => step.length > 0) })),
  };
  return structuredClone(result);
}

export function getPlayerView(pkg: ReadingPackage, session: ReadingSession): PlayerView {
  const projection = projectReadingPackage(pkg, session);
  const scene = projection.scenes.find((item) => item.id === session.sceneId) ?? null;
  const beat = scene?.beats.at(session.beatIndex) ?? null;
  const atSceneEnd = scene !== null && session.beatIndex >= scene.beats.length - 1;
  return {
    scene, beat, speaker: beat?.speakerId ? projection.cast.find((item) => item.id === beat.speakerId) ?? null : null,
    choices: scene && atSceneEnd ? projection.choices.filter(choice => {
      if (choice.fromSceneId !== scene.id || !conditionMatches(choice.condition, session)) return false;
      const target = pkg.scenes.find(row => row.id === choice.targetSceneId);
      if (!target) return false;
      const candidate = { ...session, routeId: target.routeId, choices: [...session.choices, { choiceId: choice.id, sceneId: scene.id, worldId: session.worldId }], readSceneIds: [...new Set([...session.readSceneIds, scene.id])] };
      return conditionMatches(target.entryCondition, candidate) && projectReadingPackage(pkg, candidate).scenes.some(row => row.id === target.id);
    }) : [],
    atSceneEnd, ended: atSceneEnd && scene?.ending === "complete",
  };
}

export function getSlideView(pkg: ReadingPackage, session: ReadingSession): SlideView {
  const projection = projectReadingPackage(pkg, session);
  const slides = projection.slides.slice().sort((left, right) => left.order - right.order || left.id.localeCompare(right.id, "en"));
  const index = slides.findIndex((item) => item.id === session.slideId);
  const slide = index >= 0 ? slides.at(index) ?? null : null;
  const note = slide ? projection.notes.find((item) => item.slideId === slide.id) ?? null : null;
  const controlled = new Set(note?.revealSteps.flat() ?? []);
  const revealed = new Set(note?.revealSteps.slice(0, Math.max(0, session.slideStep)).flat() ?? []);
  return { slide, note, index, total: slides.length, visibleBody: slide?.body.filter((block) => !controlled.has(block.id) || revealed.has(block.id)) ?? [] };
}
