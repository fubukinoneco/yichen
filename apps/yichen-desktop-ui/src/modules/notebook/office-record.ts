import type { NotebookOfficeRecord } from "../../../../../.tmp/yichen-contracts/index.js";
import { cloneNativeOfficeDocument, type NativeOfficeDocument, type OfficeDocumentKind, type OfficeRevision } from "../../tools/office/index.js";

export type OfficeRecord = Omit<NotebookOfficeRecord, "kind" | "nativeDocument"> & Readonly<{
  kind: OfficeDocumentKind;
  nativeDocument: NativeOfficeDocument;
}>;
export type OfficeSummary = Pick<OfficeRecord, "id" | "title" | "kind" | "revision" | "updatedAt">;

export function isOfficeKind(value: unknown): value is OfficeDocumentKind {
  return value === "workbook" || value === "deck";
}

export function officeRevision(value: OfficeRevision | null): number | null {
  if (value === null) return null;
  if (!/^[1-9][0-9]*$/u.test(value)) throw new Error("notebook.office_invalid_revision");
  const revision = Number(value);
  if (!Number.isSafeInteger(revision) || revision < 1 || String(revision) !== value) throw new Error("notebook.office_invalid_revision");
  return revision;
}

export function readOfficeRecord(input: unknown, stored = true): OfficeRecord {
  if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error("notebook.office_invalid_record");
  const value = input as Record<string, unknown>;
  const keys = ["recordVersion", "kind", "id", "title", "revision", "updatedAt", "nativeDocument"];
  if (Object.keys(value).length !== keys.length || keys.some((key) => !Object.hasOwn(value, key))
    || value.recordVersion !== 1 || !isOfficeKind(value.kind)
    || !Number.isSafeInteger(value.revision) || (value.revision as number) < (stored ? 1 : 0)
    || typeof value.updatedAt !== "string" || (stored ? !Number.isFinite(Date.parse(value.updatedAt)) : value.updatedAt !== "")) {
    throw new Error("notebook.office_invalid_record");
  }
  const document = cloneNativeOfficeDocument(value.nativeDocument as NativeOfficeDocument);
  if (value.id !== document.id || value.title !== document.title || value.kind !== document.kind) throw new Error("notebook.office_record_identity_mismatch");
  return { recordVersion: 1, kind: document.kind, id: document.id, title: document.title,
    revision: value.revision as number, updatedAt: value.updatedAt, nativeDocument: document };
}

/** Pending requests use stable metadata; native CAS supplies the saved revision/date. */
export function officeRecordForWrite(document: NativeOfficeDocument, expectedRevision: OfficeRevision | null): OfficeRecord {
  const nativeDocument = cloneNativeOfficeDocument(document);
  return { recordVersion: 1, kind: nativeDocument.kind, id: nativeDocument.id, title: nativeDocument.title,
    revision: officeRevision(expectedRevision) ?? 0, updatedAt: "", nativeDocument };
}

function orderedJson(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(orderedJson);
  if (value && typeof value === "object") return Object.fromEntries(Object.keys(value).sort().map((key) => [key, orderedJson((value as Record<string, unknown>)[key])]));
  return value;
}

export function sameOfficeDocument(left: NativeOfficeDocument, right: NativeOfficeDocument): boolean {
  return JSON.stringify(orderedJson(left)) === JSON.stringify(orderedJson(right));
}

export function officeSummary(record: OfficeRecord): OfficeSummary {
  return { id: record.id, title: record.title, kind: record.kind, revision: record.revision, updatedAt: record.updatedAt };
}
