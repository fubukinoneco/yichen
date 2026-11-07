import { readingPackageSchema, type JsonSchema } from "./schema.js";
import { isPlainObject } from "./records.js";
import { canonicalReadingJson } from "./json.js";
import { validatePackage, validateSchema } from "./validation.js";
import type { CastMember, Checkpoint, Evidence, Explanation, Knowledge, ModeDetail, PackageOverview, PresenterNote, ReadingMode, ReadingPackage, Reference, Relation, Scene, Slide, Study, StudyUnit } from "./types.js";

export type ReadingFormId = "C01" | "C02" | "C03" | "C04" | "C05" | "C06" | "C07" | "C08" | "A01" | "T01" | "N01" | "V01" | "V02" | "V03" | "P01" | "P02";
export interface ReadingFormRow { recordKind: string; value: unknown }
export interface ReadingFormDescription { id: ReadingFormId; title: string; recordKinds: readonly string[]; rowCount: number; schema: JsonSchema }
export interface ReadingFormMutation { mutationId: string; expectedRevision: number; formId: ReadingFormId; upserts: ReadingFormRow[]; removeRowIds: string[] }
export interface ReadingFormDraft {
  revision: number; package: ReadingPackage;
  mutations: { mutationId: string; body: string; revision: number }[];
  seal: { draftRevision: number; packageId: string; packageRevision: number } | null;
}

export const MAX_FORM_MUTATION_BYTES = 192 * 1024;
export const MAX_FORM_PAGE_BYTES = 192 * 1024;
export const MAX_FORM_DRAFT_BYTES = 8 * 1024 * 1024;
export const MAX_FORM_RECEIPT_BODY_BYTES = 4 * 1024 * 1024;

const COMMON_FORMS: ReadonlyArray<{ id: ReadingFormId; title: string; kinds: readonly string[] }> = [
  { id: "C01", title: "总纲与学习单元", kinds: ["Overview", "Unit"] }, { id: "C02", title: "章节与段落研究", kinds: ["Study"] },
  { id: "C03", title: "知识项", kinds: ["Knowledge"] }, { id: "C04", title: "前后文关系", kinds: ["Relation"] },
  { id: "C05", title: "证据", kinds: ["Evidence"] }, { id: "C06", title: "预写解释", kinds: ["Explanation"] },
  { id: "C07", title: "检查点", kinds: ["Checkpoint"] }, { id: "C08", title: "相关文献", kinds: ["Reference"] },
];
const PRESENTATION_FORMS: ReadonlyArray<{ id: ReadingFormId; title: string; kinds: readonly string[] }> = [
  { id: "V01", title: "角色与舞台", kinds: ["Cast"] }, { id: "V02", title: "场景与节拍", kinds: ["Scene"] },
  { id: "V03", title: "选择与路线", kinds: ["Choice"] }, { id: "P01", title: "课件页面", kinds: ["Slide"] }, { id: "P02", title: "讲者备注与揭示", kinds: ["Note"] },
];
const specificForm = (mode: ReadingMode): { id: ReadingFormId; title: string; kinds: readonly string[] } => mode === "academic" ? { id: "A01", title: "学术专表", kinds: ["ModeDetail"] } : mode === "textbook" ? { id: "T01", title: "教学专表", kinds: ["ModeDetail"] } : { id: "N01", title: "小说专表", kinds: ["ModeDetail"] };
const row = (recordKind: string, value: unknown): ReadingFormRow => ({ recordKind, value });

function formRows(pkg: ReadingPackage, id: ReadingFormId): ReadingFormRow[] {
  switch (id) {
    case "C01": return [row("Overview", pkg.meta.overview), ...pkg.units.map(value => row("Unit", value))];
    case "C02": return pkg.studies.map(value => row("Study", value));
    case "C03": return pkg.knowledge.map(value => row("Knowledge", value));
    case "C04": return pkg.relations.map(value => row("Relation", value));
    case "C05": return pkg.evidence.map(value => row("Evidence", value));
    case "C06": return pkg.explanations.map(value => row("Explanation", value));
    case "C07": return pkg.checkpoints.map(value => row("Checkpoint", value));
    case "C08": return pkg.references.map(value => row("Reference", value));
    case "A01": case "T01": case "N01": if (specificForm(pkg.meta.mode).id !== id) throw new Error("reading_form.mode_mismatch"); return pkg.modeDetails.map(value => row("ModeDetail", value));
    case "V01": return pkg.cast.map(value => row("Cast", value));
    case "V02": return pkg.scenes.map(value => row("Scene", value));
    case "V03": return pkg.choices.map(value => row("Choice", value));
    case "P01": return pkg.slides.map(value => row("Slide", value));
    case "P02": return pkg.notes.map(value => row("Note", value));
  }
}

export function describeReadingForms(pkg: ReadingPackage): ReadingFormDescription[] {
  return structuredClone([...COMMON_FORMS, specificForm(pkg.meta.mode), ...PRESENTATION_FORMS].map(form => ({
    id: form.id, title: form.title, recordKinds: form.kinds, rowCount: formRows(pkg, form.id).length,
    schema: { $schema: "https://json-schema.org/draft/2020-12/schema", $id: `schema:reading-form-${form.id}-v1`,
      anyOf: form.kinds.map(kind => ({ type: "object", required: ["recordKind", "value"], additionalProperties: false,
        properties: { recordKind: { type: "string", enum: [kind] }, value: { $ref: `#/$defs/${kind}` } } })), $defs: readingPackageSchema.$defs ?? {} },
  })));
}

function immutableDraft(draft: ReadingFormDraft): ReadingFormDraft {
  const queue: object[] = [draft];
  const seen = new Set<object>();
  for (let cursor = 0; cursor < queue.length; cursor++) {
    const value = queue.at(cursor)!; if (seen.has(value)) continue; seen.add(value);
    for (const child of Object.values(value)) if (child !== null && typeof child === "object") queue.push(child);
    Object.freeze(value);
  }
  return draft;
}

export function createReadingFormDraft(pkg: ReadingPackage): ReadingFormDraft {
  const issues = validateSchema(pkg);
  if (issues.length) throw new Error(`reading_form.invalid_shape:${issues[0]!.code}`);
  if (utf8Bytes(pkg) > MAX_FORM_DRAFT_BYTES) throw new Error("reading_form.draft_too_large");
  return immutableDraft({ revision: 1, package: structuredClone(pkg), mutations: [], seal: null });
}

export function readReadingFormRows(draft: ReadingFormDraft, id: ReadingFormId, request: { expectedRevision: number; offset: number; limit: number }, allowedRowIds?: ReadonlySet<string>): { revision: number; rows: ReadingFormRow[]; nextOffset: number | null; total: number } {
  if (request.expectedRevision !== draft.revision) throw new Error("reading_form.revision_conflict");
  if (!Number.isSafeInteger(request.offset) || request.offset < 0 || !Number.isSafeInteger(request.limit) || request.limit < 1 || request.limit > 100) throw new Error("reading_form.invalid_page");
  const all = allowedRowIds ? formRows(draft.package, id).filter(item => allowedRowIds.has(rowId(item))) : formRows(draft.package, id); const rows: ReadingFormRow[] = [];
  if (!all) throw new Error("reading_form.unknown");
  if (request.offset > all.length) throw new Error("reading_form.invalid_page");
  for (const value of all.slice(request.offset, request.offset + request.limit)) {
    if (utf8Bytes([...rows, value]) > MAX_FORM_PAGE_BYTES) { if (!rows.length) throw new Error("reading_form.row_too_large"); break; }
    rows.push(value);
  }
  const next = request.offset + rows.length;
  return { revision: draft.revision, rows: structuredClone(rows), nextOffset: next < all.length ? next : null, total: all.length };
}

const utf8Bytes = (value: unknown) => new TextEncoder().encode(JSON.stringify(value)).byteLength;
const rowId = (value: ReadingFormRow) => {
  if (!isPlainObject(value.value) || typeof value.value.id !== "string") throw new Error("reading_form.row_id_missing");
  return value.value.id;
};

function replaceRows(pkg: ReadingPackage, id: ReadingFormId, rows: ReadingFormRow[]): ReadingPackage {
  const next = structuredClone(pkg); const values = rows.map(entry => entry.value);
  switch (id) {
    case "C01": {
      const overviews = rows.filter(entry => entry.recordKind === "Overview");
      if (overviews.length !== 1) throw new Error("reading_form.overview_required");
      next.meta.overview = overviews[0]!.value as PackageOverview; next.units = rows.filter(entry => entry.recordKind === "Unit").map(entry => entry.value as StudyUnit); break;
    }
    case "C02": next.studies = values as Study[]; break;
    case "C03": next.knowledge = values as Knowledge[]; break;
    case "C04": next.relations = values as Relation[]; break;
    case "C05": next.evidence = values as Evidence[]; break;
    case "C06": next.explanations = values as Explanation[]; break;
    case "C07": next.checkpoints = values as Checkpoint[]; break;
    case "C08": next.references = values as Reference[]; break;
    case "A01": case "T01": case "N01": next.modeDetails = values as ModeDetail[]; break;
    case "V01": next.cast = values as CastMember[]; break;
    case "V02": next.scenes = values as Scene[]; break;
    case "V03": next.choices = values as ReadingPackage["choices"]; break;
    case "P01": next.slides = values as Slide[]; break;
    case "P02": next.notes = values as PresenterNote[]; break;
  }
  return next;
}

/** Pure business decision only: no files, task submission, host grant or durable receipt. */
export function writeReadingFormRows(draft: ReadingFormDraft, mutation: ReadingFormMutation): { draft: ReadingFormDraft; duplicate: boolean } {
  if (!isPlainObject(mutation) || Object.keys(mutation).sort().join(",") !== "expectedRevision,formId,mutationId,removeRowIds,upserts" || typeof mutation.mutationId !== "string" || !/^[a-zA-Z][a-zA-Z0-9_.:-]{0,127}$/u.test(mutation.mutationId) || !Number.isSafeInteger(mutation.expectedRevision) || mutation.expectedRevision < 1 || !Array.isArray(mutation.upserts) || !Array.isArray(mutation.removeRowIds) || mutation.removeRowIds.some(id => typeof id !== "string") || mutation.upserts.length + mutation.removeRowIds.length < 1 || mutation.upserts.length + mutation.removeRowIds.length > 100) throw new Error("reading_form.invalid_mutation");
  const body = canonicalReadingJson(mutation);
  if (new TextEncoder().encode(body).byteLength > MAX_FORM_MUTATION_BYTES) throw new Error("reading_form.mutation_too_large");
  const previous = draft.mutations.find(item => item.mutationId === mutation.mutationId);
  if (previous) { if (previous.body !== body) throw new Error("reading_form.mutation_conflict"); return { draft, duplicate: true }; }
  if (draft.seal) throw new Error("reading_form.sealed");
  if (mutation.expectedRevision !== draft.revision) throw new Error("reading_form.revision_conflict");
  const description = describeReadingForms(draft.package).find(form => form.id === mutation.formId);
  if (!description) throw new Error("reading_form.mode_mismatch");
  for (const value of mutation.upserts) {
    const issues = validateSchema(value, description.schema);
    if (issues.length) throw new Error(`reading_form.invalid_row:${issues[0]!.code}`);
    if (value.recordKind === "ModeDetail" && (!isPlainObject(value.value) || value.value.mode !== draft.package.meta.mode)) throw new Error("reading_form.mode_mismatch");
  }
  const upsertIds = mutation.upserts.map(rowId);
  if (new Set(upsertIds).size !== upsertIds.length || new Set(mutation.removeRowIds).size !== mutation.removeRowIds.length || mutation.removeRowIds.some(id => upsertIds.includes(id))) throw new Error("reading_form.duplicate_mutation_row");
  const existing = formRows(draft.package, mutation.formId);
  if (mutation.removeRowIds.some(id => !existing.some(item => rowId(item) === id))) throw new Error("reading_form.row_missing");
  const rows = new Map(existing.filter(item => !mutation.removeRowIds.includes(rowId(item))).map(item => [rowId(item), item]));
  for (const value of mutation.upserts) { const old = rows.get(rowId(value)); if (old && old.recordKind !== value.recordKind) throw new Error("reading_form.record_kind_conflict"); rows.set(rowId(value), value); }
  const candidate = replaceRows(draft.package, mutation.formId, [...rows.values()]);
  if (utf8Bytes(candidate) > MAX_FORM_DRAFT_BYTES) throw new Error("reading_form.draft_too_large");
  const receipts = [...draft.mutations, { mutationId: mutation.mutationId, body, revision: draft.revision + 1 }];
  if (receipts.length > 512 || utf8Bytes(receipts) > MAX_FORM_RECEIPT_BODY_BYTES) throw new Error("reading_form.mutation_history_limit");
  return { draft: immutableDraft({ revision: draft.revision + 1, package: candidate, mutations: receipts, seal: null }), duplicate: false };
}

export const checkReadingFormDraft = (draft: ReadingFormDraft) => validatePackage(draft.package);

export function sealReadingFormDraft(draft: ReadingFormDraft): ReadingFormDraft {
  if (draft.seal) return draft;
  const result = checkReadingFormDraft(draft);
  if (!result.valid || draft.package.meta.completionLevel === "incomplete") throw new Error(`reading_form.seal_rejected:${result.issues[0]?.code ?? "incomplete"}`);
  return immutableDraft({ ...structuredClone(draft), seal: { draftRevision: draft.revision, packageId: draft.package.meta.id, packageRevision: draft.package.meta.revision } });
}
