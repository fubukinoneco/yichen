import type {
  NotebookCheckpoint, NotebookCommitResult, NotebookDocumentSummary, NotebookRecoveryIntent,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type {
  OfficeCheckpoint, OfficeOwnerIdentity, OfficeOwnerPort, OfficeOperationResult, OfficeSaveRequest, OfficeSaveResult,
} from "../../tools/office/index.js";
import { isOfficeKind, officeRecordForWrite, officeRevision, readOfficeRecord, sameOfficeDocument, type OfficeRecord, type OfficeSummary } from "./office-record.js";

type ScopedInvoker = <T>(command: string, payload: object) => Promise<T>;
export type OfficeOwnerBinding = Readonly<{
  port: OfficeOwnerPort;
  draftId: string;
}>;

const validInteger = (value: number) => Number.isSafeInteger(value) && value >= 0;
const objectKind = (value: unknown) => value && typeof value === "object" ? (value as { kind?: unknown }).kind : undefined;

export class NotebookOfficeRepository {
  readonly identity: OfficeOwnerIdentity;
  constructor(
    identity: OfficeOwnerIdentity,
    private readonly invoke: ScopedInvoker,
    private readonly catalog: () => Promise<NotebookDocumentSummary[]>,
    private readonly maxRecordBytes: number,
  ) { this.identity = Object.freeze({ ...identity }); }

  async list(): Promise<OfficeSummary[]> {
    return (await this.catalog()).filter((row) => isOfficeKind(row.kind)).map((row) => {
      if (!row.id || typeof row.title !== "string" || !Number.isSafeInteger(row.revision) || row.revision < 1 || !Number.isFinite(Date.parse(row.updated_at))) throw new Error("notebook.office_invalid_summary");
      return { id: row.id, title: row.title, kind: row.kind as OfficeSummary["kind"], revision: row.revision, updatedAt: row.updated_at };
    }).sort((left, right) => right.updatedAt.localeCompare(left.updatedAt) || left.id.localeCompare(right.id));
  }

  async load(id: string): Promise<OfficeRecord | null> {
    const value = await this.invoke<unknown>("notebook.get", { document_id: id });
    if (value === null) return null;
    const record = readOfficeRecord(value);
    if (record.id !== id) throw new Error("notebook.office_record_identity_mismatch");
    return record;
  }

  async checkpoints(instanceId: string): Promise<NotebookCheckpoint[]> {
    const rows = await this.invoke<NotebookCheckpoint[]>("notebook.checkpoint_get", { instance_id: instanceId });
    return rows.filter((row) => isOfficeKind(objectKind(row.document))).map((row) => this.readCheckpoint(row, instanceId));
  }

  private readCheckpoint(row: NotebookCheckpoint, instanceId: string): NotebookCheckpoint {
    const document = readOfficeRecord(row.document, false);
    if (row.instance_id !== instanceId || document.id !== row.document_id || !row.draft_id
      || !validInteger(row.generation) || !Number.isSafeInteger(row.revision) || row.revision < 1
      || (row.base_revision !== null && (!Number.isSafeInteger(row.base_revision) || row.base_revision < 1))
      || document.revision !== (row.base_revision ?? 0)) throw new Error("notebook.office_invalid_checkpoint");
    const intent = row.recovery_intent ?? null;
    if (intent) {
      const pending = readOfficeRecord(intent.document, false);
      if (intent.version !== 1 || !intent.operation_id || intent.document_id !== row.document_id || intent.draft_id !== row.draft_id
        || !validInteger(intent.generation) || intent.generation > row.generation
        || intent.expected_revision !== row.base_revision || pending.revision !== (intent.expected_revision ?? 0)
        || pending.id !== row.document_id || pending.kind !== document.kind) throw new Error("notebook.office_invalid_recovery_intent");
    }
    return { ...row, document, recovery_intent: intent };
  }

  bind(input: {
    instanceId: string;
    documentId: string;
    draftId?: string;
    onSaved?(record: OfficeRecord): void;
  }): OfficeOwnerBinding {
    const draftId = input.draftId ?? `office-draft-${crypto.randomUUID()}`;
    let checkpoint: NotebookCheckpoint | null = null;
    // One serial session has at most one unresolved immutable operation.
    let pending: NotebookRecoveryIntent | null = null;
    let confirmedOperationId: string | null = null;
    const checkId = (id: string) => { if (id !== input.documentId) throw new Error("notebook.office_owner_target_mismatch"); };
    const enforceBudget = (record: OfficeRecord) => {
      if (new TextEncoder().encode(JSON.stringify(record)).byteLength > this.maxRecordBytes) throw new Error("notebook.document_too_large");
    };
    const restoreCheckpoint = (row: NotebookCheckpoint | null): OfficeCheckpoint | null => {
      checkpoint = row;
      if (!row) return null;
      const record = readOfficeRecord(row.document, false);
      pending = row.recovery_intent ?? null;
      return { document: record.nativeDocument, generation: row.generation, baseRevision: row.base_revision === null ? null : String(row.base_revision),
        ...(pending ? { pendingSave: { generation: pending.generation, request: {
          operationId: pending.operation_id, expectedRevision: pending.expected_revision === null ? null : String(pending.expected_revision),
          document: readOfficeRecord(pending.document, false).nativeDocument,
        } } } : {}) };
    };
    const validateSaved = (result: NotebookCommitResult, operationId: string): OfficeSaveResult => {
      if (!pending || pending.operation_id !== operationId) throw new Error("notebook.office_unbound_operation");
      const saved = readOfficeRecord(result.document), requested = readOfficeRecord(pending.document, false);
      const expectedNext = (pending.expected_revision ?? 0) + 1;
      if (result.receipt.operation_id !== operationId || result.receipt.document_id !== input.documentId
        || saved.id !== input.documentId || result.receipt.revision !== saved.revision || saved.revision !== expectedNext
        || result.receipt.updated_at !== saved.updatedAt || !sameOfficeDocument(saved.nativeDocument, requested.nativeDocument)) {
        throw new Error("notebook.office_invalid_commit_receipt");
      }
      input.onSaved?.(saved);
      confirmedOperationId = operationId;
      return { status: "saved", operationId, revision: String(saved.revision) };
    };
    const query = async (operationId: string): Promise<OfficeOperationResult> => {
      if (!pending || pending.operation_id !== operationId) throw new Error("notebook.office_unbound_operation");
      try {
        const result = await this.invoke<NotebookCommitResult | null>("notebook.operation_get", { operation_id: operationId });
        return result ? validateSaved(result, operationId) : { status: "not_found", operationId };
      } catch (error) {
        const code = (error as { code?: string })?.code;
        if (code === "identity.authentication_required" || code === "remote.request_context_changed" || code?.includes("scope")) throw error;
        return { status: "unknown", operationId };
      }
    };
    const port: OfficeOwnerPort = {
      identity: Object.freeze({ ...this.identity }),
      load: async (id) => { checkId(id); const record = await this.load(id); return record ? { document: record.nativeDocument, revision: String(record.revision) } : null; },
      save: async (request: OfficeSaveRequest) => {
        checkId(request.document.id);
        const expected = officeRevision(request.expectedRevision);
        if (!pending || pending.operation_id !== request.operationId || pending.expected_revision !== expected
          || !sameOfficeDocument(readOfficeRecord(pending.document, false).nativeDocument, request.document)) throw new Error("notebook.office_unbound_operation");
        try {
          const result = await this.invoke<NotebookCommitResult>("notebook.commit", {
            operation_id: pending.operation_id, document_id: pending.document_id, expected_revision: pending.expected_revision,
            document: pending.document, draft_id: pending.draft_id, draft_generation: pending.generation,
          });
          return validateSaved(result, request.operationId);
        } catch (error) {
          const failure = error as { code?: string; currentRevision?: number; safeParams?: { actual_revision?: number } };
          if (failure.code === "notebook.revision_conflict") {
            const revision = failure.currentRevision ?? failure.safeParams?.actual_revision ?? null;
            if (revision !== null && (!Number.isSafeInteger(revision) || revision < 1)) return { status: "unknown", operationId: request.operationId };
            return { status: "conflict", operationId: request.operationId, actualRevision: revision === null ? null : String(revision) };
          }
          if (failure.code === "identity.authentication_required" || failure.code === "remote.request_context_changed" || failure.code?.includes("scope")) throw error;
          const result = await query(request.operationId);
          return result.status === "not_found" || result.status === "staging" ? { status: "unknown", operationId: request.operationId } : result;
        }
      },
      queryOperation: query,
      checkpoint: async (value) => {
        checkId(value.document.id);
        if (!validInteger(value.generation)) throw new Error("notebook.office_invalid_checkpoint");
        const document = officeRecordForWrite(value.document, value.baseRevision); enforceBudget(document);
        const intent: NotebookRecoveryIntent | null = value.pendingSave ? {
          version: 1,
          operation_id: value.pendingSave.request.operationId, document_id: input.documentId,
          expected_revision: officeRevision(value.pendingSave.request.expectedRevision),
          document: officeRecordForWrite(value.pendingSave.request.document, value.pendingSave.request.expectedRevision),
          draft_id: draftId, generation: value.pendingSave.generation,
        } : null;
        if (intent) {
          if (intent.document_id !== (intent.document as OfficeRecord).id || intent.expected_revision !== officeRevision(value.baseRevision)
            || !validInteger(intent.generation) || intent.generation > value.generation) throw new Error("notebook.office_invalid_recovery_intent");
          enforceBudget(intent.document as OfficeRecord);
        }
        const row = await this.invoke<NotebookCheckpoint>("notebook.checkpoint_put", {
          instance_id: input.instanceId, draft_id: draftId, document_id: input.documentId,
          expected_checkpoint_revision: checkpoint?.revision ?? null, base_revision: officeRevision(value.baseRevision), generation: value.generation,
          document, recovery_intent: intent,
        });
        const accepted = this.readCheckpoint(row, input.instanceId);
        const acceptedIntent = accepted.recovery_intent ?? null;
        if (accepted.draft_id !== draftId || accepted.document_id !== input.documentId || accepted.generation !== value.generation
          || accepted.base_revision !== officeRevision(value.baseRevision)
          || !sameOfficeDocument(readOfficeRecord(accepted.document, false).nativeDocument, value.document)
          || !!acceptedIntent !== !!intent
          || (intent && acceptedIntent && (acceptedIntent.operation_id !== intent.operation_id || acceptedIntent.generation !== intent.generation
            || acceptedIntent.expected_revision !== intent.expected_revision
            || !sameOfficeDocument(readOfficeRecord(acceptedIntent.document, false).nativeDocument, readOfficeRecord(intent.document, false).nativeDocument)))) {
          throw new Error("notebook.office_checkpoint_identity_mismatch");
        }
        checkpoint = accepted; pending = accepted.recovery_intent ?? null;
      },
      loadCheckpoint: async (id) => {
        checkId(id);
        const rows = await this.checkpoints(input.instanceId);
        return restoreCheckpoint(rows.find((row) => row.document_id === id && row.draft_id === draftId) ?? null);
      },
      clearCheckpoint: async (id, generation) => {
        checkId(id);
        if (!validInteger(generation)) throw new Error("notebook.office_invalid_checkpoint");
        if (!checkpoint) return;
        if (!confirmedOperationId || (checkpoint.recovery_intent && checkpoint.recovery_intent.operation_id !== confirmedOperationId)) return;
        const result = await this.invoke<{ cleared: boolean }>("notebook.checkpoint_clear", {
          instance_id: input.instanceId, draft_id: draftId, document_id: id,
          operation_id: confirmedOperationId,
          expected_checkpoint_revision: checkpoint.revision, through_generation: generation,
        });
        if (typeof result.cleared !== "boolean") throw new Error("notebook.office_invalid_checkpoint_clear");
        if (result.cleared) checkpoint = null;
      },
    };
    return { port, draftId };
  }
}

export type NotebookOfficeRepositoryPort = Pick<NotebookOfficeRepository, "identity" | "list" | "load" | "checkpoints" | "bind">;
