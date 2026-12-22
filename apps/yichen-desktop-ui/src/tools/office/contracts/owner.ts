import type { NativeOfficeDocument } from "./models.js";

export type OfficeOwnerIdentity = Readonly<{
  ownerId: string;
  workspaceId: string;
}>;

export type OfficeRevision = string;

export type OfficeStoredDocument = Readonly<{
  document: NativeOfficeDocument;
  revision: OfficeRevision;
}>;

export type OfficeSaveRequest = Readonly<{
  operationId: string;
  document: NativeOfficeDocument;
  expectedRevision: OfficeRevision | null;
}>;

export type OfficeSaveResult =
  | Readonly<{ status: "saved"; operationId: string; revision: OfficeRevision }>
  | Readonly<{
      status: "conflict";
      operationId: string;
      actualRevision: OfficeRevision | null;
    }>
  | Readonly<{ status: "rejected"; operationId: string; code: string }>
  | Readonly<{ status: "unknown"; operationId: string }>;

export type OfficeOperationResult =
  | OfficeSaveResult
  | Readonly<{
      status: "not_found";
      operationId: string;
    }>
  | Readonly<{
      /** Native writer verified the same immutable operation is accepted but not fully uploaded. */
      status: "staging";
      operationId: string;
    }>;

export type OfficeCheckpoint = Readonly<{
  document: NativeOfficeDocument;
  generation: number;
  baseRevision: OfficeRevision | null;
  pendingSave?: Readonly<{ request: OfficeSaveRequest; generation: number }>;
}>;

/** Bound by the caller to one authorized owner; no accounts or authorization here. */
export interface OfficeOwnerPort {
  readonly identity: OfficeOwnerIdentity;
  load(documentId: string): Promise<OfficeStoredDocument | null>;
  save(request: OfficeSaveRequest): Promise<OfficeSaveResult>;
  queryOperation(operationId: string): Promise<OfficeOperationResult>;
  checkpoint(value: OfficeCheckpoint): Promise<void>;
  loadCheckpoint(documentId: string): Promise<OfficeCheckpoint | null>;
  clearCheckpoint(documentId: string, throughGeneration: number): Promise<void>;
}
