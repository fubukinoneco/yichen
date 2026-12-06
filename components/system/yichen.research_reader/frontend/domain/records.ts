import type { ContentBlock, ReadingPackage, RecordBase, SemanticDependency, Visibility } from "./types.js";

export interface RecordInfo {
  id: string; kind: string; revision: number; worldId: string | null; visibility: Visibility | null;
  dependencies: SemanticDependency[]; value: unknown;
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function allContentBlocks(pkg: ReadingPackage): { block: ContentBlock; owner: RecordBase }[] {
  const result: { block: ContentBlock; owner: RecordBase }[] = [];
  const add = (owner: RecordBase, blocks: ContentBlock[]) => { for (const block of blocks) result.push({ block, owner }); };
  for (const item of [...pkg.knowledge, ...pkg.explanations, ...pkg.modeDetails, ...pkg.slides]) add(item, item.body);
  for (const scene of pkg.scenes) for (const beat of scene.beats) add(beat, beat.body);
  for (const item of pkg.notes) { add(item, item.body); add(item, item.answer); }
  for (const item of pkg.checkpoints) {
    add(item, item.question); add(item, item.hints); add(item, item.solution);
    for (const option of item.options) add(item, option.feedback);
  }
  return result;
}

export function getRecordIndex(pkg: ReadingPackage): Map<string, RecordInfo> {
  const index = new Map<string, RecordInfo>();
  const raw = (id: string, kind: string, value: unknown, revision = 1, worldId: string | null = null, visibility: Visibility | null = null, dependencies: SemanticDependency[] = []) => index.set(id, { id, kind, value, revision, worldId, visibility, dependencies });
  const row = (kind: string, value: RecordBase) => raw(value.id, kind, value, value.revision, value.worldId, value.visibility, value.semanticDependencies);
  for (const world of pkg.meta.worlds) raw(world.id, "world", world);
  for (const asset of pkg.meta.assets) raw(asset.id, "asset", asset);
  for (const source of pkg.sources) {
    raw(source.id, "source", source);
    for (const block of source.blocks) raw(block.id, "source_block", block, 1, null, block.visibility);
    for (const span of source.spans) {
      const block = source.blocks.find(item => item.id === span.blockId);
      raw(span.id, "span", span, 1, null, block?.visibility ?? null);
    }
  }
  row("overview", pkg.meta.overview);
  for (const objective of pkg.meta.overview.objectives) raw(objective.id, "objective", objective, pkg.meta.overview.revision, pkg.meta.overview.worldId, pkg.meta.overview.visibility);
  const families = { unit: pkg.units, study: pkg.studies, knowledge: pkg.knowledge, relation: pkg.relations, evidence: pkg.evidence, explanation: pkg.explanations, checkpoint: pkg.checkpoints, reference: pkg.references, mode_detail: pkg.modeDetails, cast: pkg.cast, scene: pkg.scenes, choice: pkg.choices, slide: pkg.slides, note: pkg.notes };
  for (const [kind, rows] of Object.entries(families)) for (const item of rows) row(kind, item);
  for (const item of pkg.scenes) for (const beat of item.beats) row("beat", beat);
  for (const item of pkg.checkpoints) for (const option of item.options) raw(option.id, "option", option, item.revision, item.worldId, item.visibility);
  for (const { block, owner } of allContentBlocks(pkg)) raw(block.id, "content", block, owner.revision, owner.worldId, block.visibility, block.semanticDependencies);
  return index;
}
