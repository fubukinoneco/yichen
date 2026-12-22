import type { NotebookSourceOpenResult } from "../../../../../.tmp/yichen-contracts/index.js";
import { resolveDocumentCapabilities, type DocumentCapabilities, type DocumentDetection, type LocalOfficeSourceEvidence } from "../../tools/document-capabilities/document-capabilities.js";
import { cloneNativeOfficeDocument, encodeNativeOfficeDocument, type NativeOfficeDocument, type OfficeOwnerIdentity,
  type OfficeOwnerPort, type OfficeSaveRequest, type OfficeSaveResult, type OfficeOperationResult, type OfficeConversionLoss } from "../../tools/office/index.js";
import type { OfficeByteFingerprint } from "../../tools/office/writeback/index.js";
import type { NotebookSourceWriter } from "../../platform/notebook-runtime.js";
import { SourceSaveNotAppliedError } from "../../tools/document-capabilities/source-save-outcome.js";
import { sameOfficeDocument } from "./office-record.js";

export type NotebookOfficeSourceFormat = "native_office" | "xlsx" | "pptx";
type PreparedSource = Readonly<{ document: NativeOfficeDocument; bytes: Uint8Array; baselineId: string }>;
type PendingSource = PreparedSource & { request: OfficeSaveRequest; completedRevision: string | null };

/** The original file remains the owner. Drafts here are hot state, not a database substitute. */
export class NotebookOfficeSource {
  readonly document: NativeOfficeDocument;
  readonly sourceId: string;
  readonly displayName: string;
  readonly format: NotebookOfficeSourceFormat;
  readonly owner: OfficeOwnerPort;
  readonly importLosses: readonly OfficeConversionLoss[];
  private readonly originalBytes: Uint8Array;
  private readonly fingerprint: OfficeByteFingerprint;
  private baselineId: string;
  private rendererReady = false;
  private localEvidence: LocalOfficeSourceEvidence | undefined;
  private prepared: PreparedSource | null = null;
  private pending: PendingSource | null = null;
  private sourceChanged = false;
  private referenceValid = true;
  private writable = true;
  private readonly listeners = new Set<() => void>();
  private messages: readonly string[] = [];

  constructor(private readonly input: {
    sourceId: string; displayName: string; format: NotebookOfficeSourceFormat; detection: DocumentDetection;
    document: NativeOfficeDocument; bytes: Uint8Array; opened: NotebookSourceOpenResult; writer: NotebookSourceWriter;
    identity: OfficeOwnerIdentity; readCurrent(): Promise<NativeOfficeDocument>;
    importLosses?: readonly OfficeConversionLoss[];
  }) {
    this.sourceId = input.sourceId; this.displayName = input.displayName; this.format = input.format;
    this.document = cloneNativeOfficeDocument(input.document);
    this.importLosses = (input.importLosses ?? []).map((loss) => Object.freeze({ ...loss }));
    if ((input.format === "xlsx" && this.document.kind !== "workbook") || (input.format === "pptx" && this.document.kind !== "deck")
      || input.bytes.byteLength !== input.opened.baseline.byte_length) throw new Error("notebook.office_source_mismatch");
    this.originalBytes = input.bytes.slice();
    this.fingerprint = Object.freeze({ sha256: input.opened.baseline.sha256, byteLength: input.opened.baseline.byte_length });
    this.baselineId = input.opened.baseline.version_id;
    const unsupported = async (): Promise<never> => { throw new Error("office.checkpoint_unsupported"); };
    this.owner = {
      identity: Object.freeze({ ...input.identity }),
      load: async (id) => {
        this.checkId(id); const document = await input.readCurrent(); this.checkId(document.id);
        return { document, revision: this.baselineId };
      },
      save: (request) => this.save(request), queryOperation: (operationId) => this.query(operationId),
      checkpoint: unsupported, loadCheckpoint: unsupported, clearCheckpoint: unsupported,
    };
  }

  subscribe(listener: () => void): () => void { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; }
  private publish(): void { for (const listener of this.listeners) listener(); }
  private checkId(id: string): void { if (id !== this.document.id) throw new Error("notebook.office_source_identity_mismatch"); }
  private checkDocument(document: NativeOfficeDocument): void {
    this.checkId(document.id);
    if (document.kind !== this.document.kind) throw new Error("notebook.office_source_identity_mismatch");
  }
  get pendingOperationId(): string | null { return this.pending?.request.operationId ?? null; }
  get initialRevision(): string { return this.input.opened.baseline.version_id; }
  get originalWriteAuthorized(): boolean { return this.input.opened.save_supported; }
  get warnings(): readonly string[] { return this.messages; }

  capabilities(): DocumentCapabilities {
    return resolveDocumentCapabilities({ detection: this.input.detection,
      source: { readable: true, writeAuthorized: this.input.opened.save_supported, actualWritable: this.input.opened.save_supported && this.writable,
        referenceValid: this.referenceValid, versionMatches: !this.sourceChanged, fingerprint: this.fingerprint },
      engines: { readerAvailable: this.rendererReady, nativeOfficeAvailable: this.rendererReady,
        ...(this.localEvidence ? { localOfficeSource: this.localEvidence } : {}) },
    });
  }

  admitRenderer(): void { this.rendererReady = true; this.publish(); }

  async enableWriteBack(document: NativeOfficeDocument, generation: number): Promise<void> {
    if (this.format !== "xlsx" || document.kind !== "workbook") throw new Error("notebook.office_writeback_profile_unavailable");
    if (!this.input.opened.save_supported || !this.referenceValid || !this.writable || this.sourceChanged) throw new Error("notebook.source_readonly");
    this.checkDocument(document);
    const writeback = await (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool().loadOfficeWriteBack();
    const result = await writeback.prepareXlsxWriteBack({ sourceBytes: this.originalBytes, expectedSourceFingerprint: this.fingerprint, document, generation });
    this.localEvidence = { format: "xlsx", profileId: result.profileId, sourceFingerprint: result.sourceFingerprint, proof: result.proof };
    this.messages = result.warnings; this.publish();
    if (!this.capabilities().actions.edit.enabled) throw new Error("notebook.office_writeback_not_admitted");
  }

  /** Runs before generic save admission; unsupported edits do not become unknown writes. */
  async prepare(document: NativeOfficeDocument, generation: number): Promise<void> {
    this.checkDocument(document);
    if (!this.capabilities().actions.save.enabled) throw new Error("notebook.source_readonly");
    if (this.pending && this.pending.completedRevision === null) throw new Error("notebook.source_save_recovery_required");
    let bytes: Uint8Array;
    if (this.format === "native_office") bytes = encodeNativeOfficeDocument(document);
    else if (this.format === "xlsx" && document.kind === "workbook") {
      const writeback = await (await import("../../tools/standard-tools/text-editor.js")).requireStandardTextEditorTool().loadOfficeWriteBack();
      const result = await writeback.prepareXlsxWriteBack({ sourceBytes: this.originalBytes, expectedSourceFingerprint: this.fingerprint, document, generation });
      this.messages = result.warnings; bytes = result.bytes;
    } else throw new Error("notebook.office_writeback_profile_unavailable");
    this.prepared = { document: cloneNativeOfficeDocument(document), bytes: bytes.slice(), baselineId: this.baselineId };
  }

  private markFailure(error: unknown): void {
    const value = error as { code?: string; message?: string }, code = value.code ?? value.message ?? "";
    if (code.includes("source_changed")) this.sourceChanged = true;
    else if (code.includes("reference_expired")) this.referenceValid = false;
    else if (code.includes("permission_denied") || code.includes("source_readonly")) this.writable = false;
    this.publish();
  }

  private async save(request: OfficeSaveRequest): Promise<OfficeSaveResult> {
    this.checkDocument(request.document);
    if (!request.expectedRevision) throw new Error("notebook.source_baseline_mismatch");
    if (this.pending?.request.operationId === request.operationId) {
      if (this.pending.request.expectedRevision !== request.expectedRevision || !sameOfficeDocument(this.pending.request.document, request.document)) throw new Error("notebook.source_operation_conflict");
      if (this.pending.completedRevision) return { status: "saved", operationId: request.operationId, revision: this.pending.completedRevision };
    } else {
      if (this.pending && this.pending.completedRevision === null) throw new Error("notebook.source_operation_conflict");
      if (!this.prepared || this.prepared.baselineId !== request.expectedRevision || request.expectedRevision !== this.baselineId
        || !sameOfficeDocument(this.prepared.document, request.document)) throw new Error("notebook.source_unprepared_snapshot");
      this.pending = { ...this.prepared, request: { ...request, document: cloneNativeOfficeDocument(request.document) }, completedRevision: null };
      this.prepared = null; this.publish();
    }
    const pending = this.pending;
    try {
      const result = await this.input.writer.write(pending.bytes, pending.baselineId, { operationId: request.operationId });
      this.baselineId = result.baselineId; pending.completedRevision = result.baselineId;
      return { status: "saved", operationId: request.operationId, revision: result.baselineId };
    } catch (error) {
      if (error instanceof SourceSaveNotAppliedError) {
        this.pending = null;
        this.markFailure(error);
        return { status: "rejected", operationId: request.operationId, code: error.code };
      }
      this.markFailure(error); throw error;
    }
  }

  private async query(operationId: string): Promise<OfficeOperationResult> {
    const pending = this.pending;
    if (!pending || pending.request.operationId !== operationId) throw new Error("notebook.source_unbound_operation");
    try {
      const receipt = await this.input.writer.queryStatus(operationId, { bytes: pending.bytes, baselineId: pending.baselineId });
      if (receipt.state === "saved" && receipt.baseline) {
        pending.completedRevision = receipt.baseline.version_id; this.baselineId = receipt.baseline.version_id;
        return { status: "saved", operationId, revision: receipt.baseline.version_id };
      }
      if (receipt.state === "staging") return { status: "staging", operationId };
      if ((receipt.state === "failed" || receipt.state === "cancelled") && !receipt.recovery_required) {
        this.pending = null;
        const code = receipt.failure === "source_changed" ? "notebook.source_changed" : `notebook.source_${receipt.failure ?? receipt.state}`;
        this.markFailure(new Error(code));
        return { status: "rejected", operationId, code };
      }
      return { status: "unknown", operationId };
    } catch (error) {
      this.markFailure(error);
      const code = (error as { code?: string }).code;
      if (code === "notebook.source_not_found") return { status: "not_found", operationId };
      return { status: "unknown", operationId };
    }
  }
}
