import {
  MAX_FORM_DRAFT_BYTES, MAX_FORM_MUTATION_BYTES, MAX_FORM_PAGE_BYTES, MAX_FORM_RECEIPT_BODY_BYTES,
  checkReadingFormDraft, createReadingFormDraft, describeReadingForms, readReadingFormRows,
  sealReadingFormDraft, writeReadingFormRows,
  type ReadingFormDraft, type ReadingFormId, type ReadingFormMutation,
} from "./forms.js";
import { canonicalReadingJson } from "./json.js";
import { isPlainObject } from "./records.js";
import { readingAssetSchema, readingPackageSchema } from "./schema.js";
import { validateSchema } from "./validation.js";
import { buildReadingTask } from "./workbench.js";
import type { AssetRecord, CompletionLevel, ReadingPackage, ReadingTaskInput, SourceSnapshot, SourceSpan } from "./types.js";

export interface ReadingTaskTarget {
  input: Omit<ReadingTaskInput, "assetBindings">;
  draft: ReadingFormDraft;
}
export interface ReadingTargetMutationIdentity { mutationId: string; expectedRevision: number }
export interface ReadingTargetSourceMutation extends ReadingTargetMutationIdentity {
  sourceRef: string; blockId: string; spanId: string; start: number; end: number;
}
export interface ReadingTargetDetailsMutation extends ReadingTargetMutationIdentity {
  title: string; description: string;
  worldEntries: { worldId: string; entrySceneId: string }[];
}
export interface ReadingTargetSealMutation extends ReadingTargetMutationIdentity {
  completionLevel: Exclude<CompletionLevel, "incomplete">;
}
export interface ReadingTaskCandidateIdentity { packageId: string; packageRevision: number }

const id = (value: unknown): value is string => typeof value === "string" && /^[a-zA-Z][a-zA-Z0-9_.:-]{0,127}$/u.test(value);
const size = (value: unknown) => new TextEncoder().encode(canonicalReadingJson(value)).byteLength;

function immutable<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) immutable(child);
    Object.freeze(value);
  }
  return value;
}

function scopeSources(input: ReadingTaskInput, sources: readonly SourceSnapshot[]): SourceSnapshot[] {
  const selected = [...input.overviewBlockIds, ...input.detailBlockIds];
  const allowed = new Set(selected);
  if (new Set(input.overviewBlockIds).size !== input.overviewBlockIds.length || new Set(input.detailBlockIds).size !== input.detailBlockIds.length
    || new Set(input.allowedGapBlockIds).size !== input.allowedGapBlockIds.length
    || input.allowedGapBlockIds.some(value => !input.detailBlockIds.includes(value))) throw new Error("reading_target.scope_invalid");
  if (new Set(sources.map(source => source.id)).size !== sources.length || new Set(input.sourceVersions.map(source => source.sourceRef)).size !== input.sourceVersions.length) throw new Error("reading_target.source_duplicate");
  const result = input.sourceVersions.map(version => {
    const source = sources.find(value => value.id === version.sourceRef && value.version === version.version);
    if (!source || validateSchema(source, { ...(readingPackageSchema.$defs?.Source ?? {}), $defs: readingPackageSchema.$defs ?? {} }).length) throw new Error("reading_target.source_invalid");
    const blocks = source.blocks.filter(block => allowed.has(block.id));
    if (!blocks.length) throw new Error("reading_target.source_unused");
    const blockIds = new Set(blocks.map(block => block.id));
    return { ...structuredClone(source), blocks: structuredClone(blocks), spans: structuredClone(source.spans.filter(span => blockIds.has(span.blockId))) };
  });
  const blocks = result.flatMap(source => source.blocks);
  if (new Set(blocks.map(block => block.id)).size !== blocks.length || selected.some(value => !blocks.some(block => block.id === value))) throw new Error("reading_target.block_not_authorised");
  if (input.allowedGapBlockIds.some(value => blocks.some(block => block.id === value && block.required))) throw new Error("reading_target.required_gap");
  return result;
}

/** A caller-owned draft only. This creates neither a grant nor a durable target. */
export function createReadingTaskTarget(input: ReadingTaskInput, sources: readonly SourceSnapshot[], candidate: ReadingTaskCandidateIdentity): ReadingTaskTarget {
  buildReadingTask(input);
  if (!id(candidate.packageId) || !Number.isSafeInteger(candidate.packageRevision) || candidate.packageRevision < 1) throw new Error("reading_target.candidate_identity_invalid");
  const scoped = scopeSources(input, sources);
  const worldId = input.mode === "novel" ? "original" : "source";
  const pkg: ReadingPackage = {
    meta: {
      id: candidate.packageId, revision: candidate.packageRevision, schemaVersion: "reading-package-v1", mode: input.mode,
      title: scoped.map(source => source.title).join(" / ").slice(0, 1000), description: "", synthetic: scoped.every(source => source.synthetic), completionLevel: "incomplete",
      sourceVersions: structuredClone(input.sourceVersions), detailBlockIds: [...input.detailBlockIds], overviewBlockIds: [...input.overviewBlockIds], allowedGapBlockIds: [...input.allowedGapBlockIds],
      worlds: [{ id: worldId, kind: input.mode === "novel" ? "original" : "source", title: input.mode === "novel" ? "原作" : "来源", entrySceneId: "intro" },
        ...(input.adaptation ? [{ id: "world.adaptation", kind: "adaptation" as const, title: "改编", entrySceneId: "scene.adaptation.entry" }] : [])],
      assets: [], overview: { id: "overview", revision: 1, worldId, visibility: { minReveal: 0, placeholderTitle: "", routes: [] }, semanticDependencies: [],
        centralQuestion: "", centralAnswer: "", spine: [], objectives: [], mainRoute: [], coverageStatement: "", openQuestions: [] },
    },
    sources: scoped, units: [], studies: [], knowledge: [], relations: [], evidence: [], explanations: [], checkpoints: [], references: [],
    modeDetails: [], cast: [], scenes: [], choices: [], slides: [], notes: [],
  };
  const { assetBindings: _unused, ...frozen } = input;
  return immutable({ input: structuredClone(frozen), draft: createReadingFormDraft(pkg) });
}

function previousMutation(target: ReadingTaskTarget, operation: string, mutation: ReadingTargetMutationIdentity): string | null {
  if (!isPlainObject(mutation) || !id(mutation.mutationId) || !Number.isSafeInteger(mutation.expectedRevision) || mutation.expectedRevision < 1) throw new Error("reading_target.invalid_mutation");
  const body = canonicalReadingJson({ operation, ...mutation });
  if (new TextEncoder().encode(body).byteLength > MAX_FORM_MUTATION_BYTES) throw new Error("reading_target.mutation_too_large");
  const previous = target.draft.mutations.find(value => value.mutationId === mutation.mutationId);
  if (previous) {
    if (previous.body !== body) throw new Error("reading_target.mutation_conflict");
    return null;
  }
  if (target.draft.seal) throw new Error("reading_target.sealed");
  if (target.draft.revision !== mutation.expectedRevision) throw new Error("reading_target.revision_conflict");
  return body;
}

function nextDraft(target: ReadingTaskTarget, pkg: ReadingPackage, mutationId: string, body: string): ReadingTaskTarget {
  if (validateSchema(pkg).length || size(pkg) > MAX_FORM_DRAFT_BYTES) throw new Error("reading_target.invalid_draft");
  const revision = target.draft.revision + 1;
  const mutations = [...target.draft.mutations, { mutationId, body, revision }];
  if (mutations.length > 512 || size(mutations) > MAX_FORM_RECEIPT_BODY_BYTES) throw new Error("reading_form.mutation_history_limit");
  return immutable({ input: target.input, draft: { revision, package: pkg, mutations, seal: null } });
}

export function describeReadingTaskTarget(target: ReadingTaskTarget) {
  return structuredClone({ requestRef: target.input.identity.requestRef, targetRef: target.input.identity.targetRef,
    targetRevision: target.input.identity.targetRevision, draftRevision: target.draft.revision, sealed: target.draft.seal !== null,
    packageId: target.draft.package.meta.id, packageRevision: target.draft.package.meta.revision,
    mode: target.input.mode, profile: target.input.profile, externalResearch: target.input.externalResearch,
    adaptationPermitted: target.input.adaptation, revealBoundary: target.input.revealBoundary,
    overviewBlockIds: target.input.overviewBlockIds, detailBlockIds: target.input.detailBlockIds,
    allowedGapBlockIds: target.input.allowedGapBlockIds, worlds: target.draft.package.meta.worlds,
    title: target.draft.package.meta.title, description: target.draft.package.meta.description,
    forms: describeReadingForms(target.draft.package).map(form => ({ id: form.id, title: form.title, recordKinds: form.recordKinds, rowCount: form.rowCount })) });
}

export function readScopedTaskSource(sources: readonly SourceSnapshot[], request: { sourceRef: string; blockId: string; offset: number; limit: number }) {
  const source = sources.find(value => value.id === request.sourceRef);
  const block = source?.blocks.find(value => value.id === request.blockId);
  if (!source || !block) throw new Error("reading_target.block_not_authorised");
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 8192) throw new Error("reading_target.invalid_page");
  const text = Array.from(block.text);
  if (request.offset > text.length) throw new Error("reading_target.invalid_page");
  return { sourceRef: source.id, sourceVersion: source.version, title: source.title, parserVersion: source.parserVersion, synthetic: source.synthetic,
    blockId: block.id, ordinal: block.ordinal, section: block.section, page: block.page, quality: block.quality, required: block.required,
    offset: request.offset, text: text.slice(request.offset, request.offset + request.limit).join(""),
    nextOffset: request.offset + request.limit < text.length ? request.offset + request.limit : null, totalCodePoints: text.length };
}

export const readReadingTaskSource = (target: ReadingTaskTarget, request: { sourceRef: string; blockId: string; offset: number; limit: number }) => readScopedTaskSource(target.draft.package.sources, request);

export function describeReadingTaskForm(target: ReadingTaskTarget, formId: ReadingFormId) {
  const form = describeReadingForms(target.draft.package).find(value => value.id === formId);
  if (!form) throw new Error("reading_form.mode_mismatch");
  return form;
}

export function listScopedTaskSourceBlocks(sources: readonly SourceSnapshot[], request: { offset: number; limit: number }) {
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("reading_target.invalid_page");
  const all = sources.flatMap(source => source.blocks.map(block => ({ sourceRef: source.id, sourceVersion: source.version, sourceTitle: source.title,
    blockId: block.id, ordinal: block.ordinal, kind: block.kind, section: block.section, page: block.page, quality: block.quality, required: block.required,
    totalCodePoints: Array.from(block.text).length })));
  if (request.offset > all.length) throw new Error("reading_target.invalid_page");
  const rows: typeof all = [];
  for (const value of all.slice(request.offset, request.offset + request.limit)) {
    if (size([...rows, value]) > MAX_FORM_PAGE_BYTES) break;
    rows.push(value);
  }
  const nextOffset = request.offset + rows.length;
  return { rows, total: all.length, nextOffset: nextOffset < all.length ? nextOffset : null };
}

export function listReadingTaskSourceBlocks(target: ReadingTaskTarget, request: { offset: number; limit: number }) {
  const page = listScopedTaskSourceBlocks(target.draft.package.sources, request);
  return { ...page, rows: page.rows.map(block => ({ ...block, overview: target.input.overviewBlockIds.includes(block.blockId),
    detail: target.input.detailBlockIds.includes(block.blockId), allowedGap: target.input.allowedGapBlockIds.includes(block.blockId) })) };
}

export const readReadingTaskForm = (target: ReadingTaskTarget, formId: ReadingFormId, request: { expectedRevision: number; offset: number; limit: number }) => readReadingFormRows(target.draft, formId, request);

export function writeReadingTaskForm(target: ReadingTaskTarget, mutation: ReadingFormMutation): { target: ReadingTaskTarget; duplicate: boolean } {
  const result = writeReadingFormRows(target.draft, mutation);
  return { target: result.draft === target.draft ? target : immutable({ input: target.input, draft: result.draft }), duplicate: result.duplicate };
}

export interface ReadingTargetBatchMutation extends ReadingTargetMutationIdentity {
  forms: Omit<ReadingFormMutation, "mutationId" | "expectedRevision">[];
  configure?: Omit<ReadingTargetDetailsMutation, "mutationId" | "expectedRevision">;
  images?: AssetRecord[];
}

/** All domain edits stay local until the worker commits this single candidate. */
export function writeReadingTaskBatch(target: ReadingTaskTarget, mutation: ReadingTargetBatchMutation): { target: ReadingTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).some(key => !["mutationId", "expectedRevision", "forms", "configure", "images"].includes(key))
    || !Array.isArray(mutation.forms) || mutation.forms.length > 14 || (!mutation.forms.length && !mutation.configure && !mutation.images?.length)
    || (mutation.images !== undefined && (!Array.isArray(mutation.images) || mutation.images.length > 16
      || mutation.images.some(image => validateSchema(image, readingAssetSchema).length || image.purpose !== "figure"
        || image.mediaType !== "image/png" || !image.available || !image.sourceSpanRef || !image.artifactSha256)
      || new Set(mutation.images.map(image => image.id)).size !== mutation.images.length))
    || mutation.forms.some(form => !isPlainObject(form) || Object.keys(form).sort().join(",") !== "formId,removeRowIds,upserts" || !Array.isArray(form.upserts) || !Array.isArray(form.removeRowIds))
    || mutation.forms.reduce((sum, form) => sum + form.upserts.length + form.removeRowIds.length, mutation.images?.length ?? 0) > 100
    || typeof mutation.mutationId !== "string" || mutation.mutationId.length > 110) throw new Error("reading_target.invalid_batch");
  const body = previousMutation(target, "batch", mutation);
  if (body === null) return { target, duplicate: true };
  let candidate = target;
  if (mutation.configure) candidate = configureReadingTaskTarget(candidate, { ...mutation.configure, mutationId: `${mutation.mutationId}.configure`, expectedRevision: candidate.draft.revision }).target;
  if (mutation.images) {
    const pkg = structuredClone(candidate.draft.package);
    for (const image of mutation.images) {
      if (!pkg.sources.some(source => source.spans.some(span => span.id === image.sourceSpanRef))) throw new Error("reading_target.image_source_invalid");
      const existing = pkg.meta.assets.findIndex(asset => asset.id === image.id);
      if (existing >= 0) throw new Error("reading_target.image_id_conflict");
      pkg.meta.assets.push(structuredClone(image));
    }
    if (pkg.meta.assets.length > 16) throw new Error("reading_target.image_limit");
    candidate = { ...candidate, draft: { ...candidate.draft, package: pkg } };
  }
  for (const [index, batchEntry] of mutation.forms.entries()) candidate = writeReadingTaskForm(candidate, { ...batchEntry, mutationId: `${mutation.mutationId}.f${index}`, expectedRevision: candidate.draft.revision }).target;
  // Internal row receipts are replaced by one externally replayable batch receipt.
  return { target: nextDraft(target, candidate.draft.package, mutation.mutationId, body), duplicate: false };
}

export function configureReadingTaskTarget(target: ReadingTaskTarget, mutation: ReadingTargetDetailsMutation): { target: ReadingTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "description,expectedRevision,mutationId,title,worldEntries"
    || typeof mutation.title !== "string" || !mutation.title.trim() || mutation.title.length > 1000 || typeof mutation.description !== "string" || mutation.description.length > 20000
    || !Array.isArray(mutation.worldEntries) || mutation.worldEntries.length !== target.draft.package.meta.worlds.length
    || mutation.worldEntries.some(value => !isPlainObject(value) || Object.keys(value).sort().join(",") !== "entrySceneId,worldId" || !id(value.worldId) || !id(value.entrySceneId))
    || new Set(mutation.worldEntries.map(value => value.worldId)).size !== mutation.worldEntries.length
    || mutation.worldEntries.some(value => !target.draft.package.meta.worlds.some(world => world.id === value.worldId))) throw new Error("reading_target.invalid_details");
  const body = previousMutation(target, "configure", mutation);
  if (body === null) return { target, duplicate: true };
  const pkg = structuredClone(target.draft.package);
  pkg.meta.title = mutation.title; pkg.meta.description = mutation.description;
  pkg.meta.worlds = pkg.meta.worlds.map(world => ({ ...world, entrySceneId: mutation.worldEntries.find(value => value.worldId === world.id)!.entrySceneId }));
  return { target: nextDraft(target, pkg, mutation.mutationId, body), duplicate: false };
}

export function addReadingTaskSourceSpan(target: ReadingTaskTarget, mutation: ReadingTargetSourceMutation): { target: ReadingTaskTarget; duplicate: boolean; span: SourceSpan } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "blockId,end,expectedRevision,mutationId,sourceRef,spanId,start"
    || !id(mutation.spanId) || !Number.isSafeInteger(mutation.start) || !Number.isSafeInteger(mutation.end) || mutation.start < 0 || mutation.end <= mutation.start || mutation.end - mutation.start > 20000) throw new Error("reading_target.invalid_span");
  const body = previousMutation(target, "source_span", mutation);
  const source = target.draft.package.sources.find(value => value.id === mutation.sourceRef);
  const block = source?.blocks.find(value => value.id === mutation.blockId);
  if (!source || !block) throw new Error("reading_target.block_not_authorised");
  const text = Array.from(block.text);
  if (mutation.end > text.length) throw new Error("reading_target.invalid_span");
  const span: SourceSpan = { id: mutation.spanId, sourceRef: source.id, sourceVersion: source.version, blockId: block.id, start: mutation.start, end: mutation.end,
    exactQuote: text.slice(mutation.start, mutation.end).join(""), prefix: text.slice(Math.max(0, mutation.start - 64), mutation.start).join(""), suffix: text.slice(mutation.end, mutation.end + 64).join("") };
  if (body === null) {
    const existing = source.spans.find(value => value.id === span.id);
    if (!existing || canonicalReadingJson(existing) !== canonicalReadingJson(span)) throw new Error("reading_target.mutation_conflict");
    return { target, duplicate: true, span: structuredClone(existing) };
  }
  if (target.draft.package.sources.some(value => value.spans.some(existing => existing.id === span.id))) throw new Error("reading_target.span_id_conflict");
  const pkg = structuredClone(target.draft.package);
  const changed = pkg.sources.find(value => value.id === source.id)!;
  changed.spans.push(span);
  return { target: nextDraft(target, pkg, mutation.mutationId, body), duplicate: false, span: structuredClone(span) };
}

export const checkReadingTaskTarget = (target: ReadingTaskTarget) => checkReadingFormDraft(target.draft);

export function sealReadingTaskTarget(target: ReadingTaskTarget, mutation: ReadingTargetSealMutation): { target: ReadingTaskTarget; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "completionLevel,expectedRevision,mutationId"
    || !["complete", "usable_with_gaps"].includes(mutation.completionLevel)) throw new Error("reading_target.invalid_seal");
  const body = previousMutation(target, "seal", mutation);
  if (body === null) return { target, duplicate: true };
  const pkg = structuredClone(target.draft.package);
  pkg.meta.completionLevel = mutation.completionLevel;
  const next = nextDraft(target, pkg, mutation.mutationId, body);
  return { target: immutable({ input: next.input, draft: sealReadingFormDraft(next.draft) }), duplicate: false };
}
