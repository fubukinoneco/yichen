import type { ReaderProfile, ReadingMode, ReadingTaskInput, SourceSnapshot } from "./domain/types.js";

export interface TaskSourceScope {
  sourceVersions: { sourceRef: string; version: string }[];
  overviewBlockIds: string[];
  detailBlockIds: string[];
  allowedGapBlockIds: string[];
}

export interface GenerateSpec extends ReaderProfile {
  mode: ReadingMode;
  scope: TaskSourceScope;
  externalResearch: boolean;
  adaptation: boolean;
  revealBoundary: number;
}

export type ScopeKind = "overview" | "detail" | "gap";

export function defaultTaskDraft(mode: ReadingMode = "academic"): GenerateSpec {
  return { mode, level: "跨专业初学者", priorKnowledge: [], mathLevel: "基础代数", goal: "理解主线、核对证据与适用边界",
    language: "简体中文", scope: { sourceVersions: [], overviewBlockIds: [], detailBlockIds: [], allowedGapBlockIds: [] },
    externalResearch: false, adaptation: false, revealBoundary: 0 };
}

function record(value: unknown): value is Record<string, unknown> { return value !== null && typeof value === "object" && !Array.isArray(value); }
function keys(value: object, expected: string): boolean { return Object.keys(value).sort().join(",") === expected; }
function text(value: unknown, limit: number): value is string { return typeof value === "string" && Array.from(value).length <= limit; }
function ids(value: unknown): value is string[] {
  return Array.isArray(value) && value.length <= 10_000 && value.every(id => text(id, 128) && !!id.trim()) && new Set(value).size === value.length;
}

export function validateTaskDraft(input: unknown): GenerateSpec {
  if (!record(input) || !keys(input, "adaptation,externalResearch,goal,language,level,mathLevel,mode,priorKnowledge,revealBoundary,scope") ||
    !["academic", "textbook", "novel"].includes(String(input.mode)) || typeof input.externalResearch !== "boolean" || typeof input.adaptation !== "boolean" ||
    !text(input.level, 2000) || !text(input.mathLevel, 2000) || !text(input.language, 2000) || !text(input.goal, 2000) ||
    !Array.isArray(input.priorKnowledge) || input.priorKnowledge.length > 32 || input.priorKnowledge.some(value => !text(value, 200)) ||
    !Number.isSafeInteger(input.revealBoundary) || Number(input.revealBoundary) < 0 || Number(input.revealBoundary) > 1_000_000) throw new Error("reader.store.invalid_draft");
  const scope = input.scope;
  if (!record(scope) || !keys(scope, "allowedGapBlockIds,detailBlockIds,overviewBlockIds,sourceVersions") ||
    !ids(scope.overviewBlockIds) || !ids(scope.detailBlockIds) || !ids(scope.allowedGapBlockIds) ||
    !Array.isArray(scope.sourceVersions) || scope.sourceVersions.length > 128 ||
    scope.sourceVersions.some(binding => !record(binding) || !keys(binding, "sourceRef,version") || !text(binding.sourceRef, 128) || !binding.sourceRef.trim() || !text(binding.version, 256) || !binding.version.trim()) ||
    new Set(scope.sourceVersions.map(binding => binding.sourceRef)).size !== scope.sourceVersions.length) throw new Error("reader.store.invalid_draft");
  const details = scope.detailBlockIds;
  if (scope.allowedGapBlockIds.some(id => !details.includes(id))) throw new Error("reader.store.invalid_draft");
  return structuredClone(input) as unknown as GenerateSpec;
}

function sameSources(scope: TaskSourceScope, sources: readonly SourceSnapshot[]): boolean {
  return scope.sourceVersions.length === sources.length && scope.sourceVersions.every(binding => sources.some(source => source.id === binding.sourceRef && source.version === binding.version));
}

export function bindTaskSources(draft: GenerateSpec, sources: readonly SourceSnapshot[]): GenerateSpec {
  const blocks = new Set(sources.flatMap(source => source.blocks.map(block => block.id)));
  if (sameSources(draft.scope, sources) && [...draft.scope.overviewBlockIds, ...draft.scope.detailBlockIds, ...draft.scope.allowedGapBlockIds].every(id => blocks.has(id))) return draft;
  return { ...draft, scope: { sourceVersions: sources.map(source => ({ sourceRef: source.id, version: source.version })), overviewBlockIds: [], detailBlockIds: [], allowedGapBlockIds: [] } };
}

export function changeTaskScope(draft: GenerateSpec, sources: readonly SourceSnapshot[], kind: ScopeKind, blockIds: readonly string[], selected: boolean): GenerateSpec {
  const next = bindTaskSources(draft, sources);
  const allBlocks = sources.flatMap(source => source.blocks);
  const known = new Set(allBlocks.map(block => block.id));
  if (blockIds.some(id => !known.has(id))) throw new Error("reader.task.unknown_block");
  const change = (current: readonly string[], available: readonly string[] = blockIds) => {
    const result = new Set(current);
    for (const id of available) { if (selected) result.add(id); else result.delete(id); }
    return sources.flatMap(source => source.blocks.filter(block => result.has(block.id)).map(block => block.id));
  };
  const overviewBlockIds = kind === "overview" ? change(next.scope.overviewBlockIds) : next.scope.overviewBlockIds;
  const detailBlockIds = kind === "detail" ? change(next.scope.detailBlockIds) : next.scope.detailBlockIds;
  const optional = new Set(allBlocks.filter(block => !block.required).map(block => block.id));
  const allowedGapBlockIds = kind === "gap" ? change(next.scope.allowedGapBlockIds, blockIds.filter(id => detailBlockIds.includes(id) && optional.has(id))) : next.scope.allowedGapBlockIds.filter(id => detailBlockIds.includes(id));
  return { ...next, scope: { ...next.scope, overviewBlockIds, detailBlockIds, allowedGapBlockIds } };
}

export function taskScopeProblems(draft: GenerateSpec, sources: readonly SourceSnapshot[]): string[] {
  const result: string[] = [];
  if (!sources.length || !sameSources(draft.scope, sources)) return ["来源版本已变化，请重新确认范围。"];
  const blocks = sources.flatMap(source => source.blocks);
  const known = new Set(blocks.map(block => block.id));
  if ([...draft.scope.overviewBlockIds, ...draft.scope.detailBlockIds, ...draft.scope.allowedGapBlockIds].some(id => !known.has(id))) result.push("选定范围包含不属于当前来源的文本块。");
  if (!draft.scope.overviewBlockIds.length) result.push("尚未选择总纲覆盖范围。");
  if (!draft.scope.detailBlockIds.length) result.push("尚未选择详细研究范围。");
  if (blocks.some(block => block.required && draft.scope.allowedGapBlockIds.includes(block.id))) result.push("必需块不能标记为允许缺口。");
  if (blocks.some(block => block.quality === "unreadable" && draft.scope.detailBlockIds.includes(block.id) && !draft.scope.allowedGapBlockIds.includes(block.id))) result.push("详细范围存在不可读块，请确认可选缺口、移出范围或提供可读版本；必需块不能豁免。");
  if (!draft.goal.trim()) result.push("请填写阅读目标。");
  return result;
}

export function freezeTaskDraft(draft: GenerateSpec, sources: readonly SourceSnapshot[], grants: { externalResearch: boolean } = { externalResearch: false }): Omit<ReadingTaskInput, "identity" | "assetBindings"> {
  const checked = validateTaskDraft(draft);
  if (checked.adaptation && checked.mode !== "novel") throw new Error("reader.task.adaptation_mode");
  if (taskScopeProblems(checked, sources).length) throw new Error("reader.task.scope_unconfirmed");
  if (checked.externalResearch && !grants.externalResearch) throw new Error("reader.task.external_research_not_granted");
  const used = new Set([...checked.scope.overviewBlockIds, ...checked.scope.detailBlockIds]);
  return structuredClone({ mode: checked.mode, profile: { level: checked.level, priorKnowledge: [...new Set(checked.priorKnowledge.map(value => value.trim()).filter(Boolean))], mathLevel: checked.mathLevel, language: checked.language, goal: checked.goal },
    sourceVersions: sources.filter(source => source.blocks.some(block => used.has(block.id))).map(source => ({ sourceRef: source.id, version: source.version })),
    overviewBlockIds: checked.scope.overviewBlockIds, detailBlockIds: checked.scope.detailBlockIds, allowedGapBlockIds: checked.scope.allowedGapBlockIds,
    externalResearch: checked.externalResearch ? "host_granted" : "disabled", adaptation: checked.adaptation, revealBoundary: checked.revealBoundary });
}
