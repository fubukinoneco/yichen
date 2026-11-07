import type {
  NotebookCheckpoint,
  NotebookCommitResult,
  NotebookDocumentSummary,
  NotebookInspectResult,
  NotebookListResult,
  NotebookScopeToken,
  NotebookTemplateRecord,
} from "../../../../../.tmp/yichen-contracts/index.js";
import {
  clone,
  type NotebookDocument,
  type PageTemplate,
} from "../../tools/document-core/contracts.js";
import {
  validateDocument,
  validateTemplate,
} from "../../tools/document-core/document-model.js";
import { NotebookOfficeRepository, type NotebookOfficeRepositoryPort } from "./office-repository.js";
import { isOfficeKind } from "./office-record.js";

export interface NotebookNativePort {
  invoke<T>(command: string, payload: unknown): Promise<T>;
}

export interface TemplateReadReport {
  templates: PageTemplate[];
  warnings: string[];
}

export class RepositoryConflictError extends Error {
  readonly code = "REVISION_CONFLICT";
  constructor(
    readonly expectedRevision: number | null,
    readonly actualRevision: number | null,
  ) {
    super(
      `Document revision conflict: expected ${expectedRevision ?? "new"}, found ${actualRevision ?? "missing"}.`,
    );
    this.name = "RepositoryConflictError";
  }
}

export class RepositoryUncertainError extends Error {
  readonly code = "SAVE_EFFECT_UNCERTAIN";
  constructor(
    readonly operationId: string,
    readonly cause: unknown,
  ) {
    super(
      "The save receipt is unavailable. The draft is retained; retry queries the same operation.",
    );
    this.name = "RepositoryUncertainError";
  }
}

export interface SaveOptions {
  operationId?: string;
  draftId?: string;
  draftGeneration?: number;
}
export interface CheckpointInput {
  instanceId: string;
  draftId: string;
  document: NotebookDocument;
  expectedCheckpointRevision: number | null;
  baseRevision: number | null;
  generation: number;
}

export interface NotebookRepositoryPort {
  readonly scopeKey: string;
  readonly office?: NotebookOfficeRepositoryPort;
  list(): Promise<NotebookDocument[]>;
  load(id: string): Promise<NotebookDocument | null>;
  save(
    document: NotebookDocument,
    expectedRevision: number | null,
    options?: SaveOptions,
  ): Promise<NotebookDocument>;
  checkpoints(instanceId: string): Promise<NotebookCheckpoint[]>;
  checkpoint(input: CheckpointInput): Promise<NotebookCheckpoint>;
  readTemplates(): Promise<TemplateReadReport>;
  saveTemplate(template: PageTemplate): Promise<PageTemplate>;
  deleteTemplate(id: string): Promise<void>;
}

export function notebookOperationId(): string {
  return `notebook-${crypto.randomUUID()}`;
}

function conflict(error: unknown, expected: number | null): never {
  const failure = error as {
    code?: string;
    currentRevision?: number;
    safeParams?: { actual_revision?: number };
  };
  if (failure?.code === "notebook.revision_conflict") {
    throw new RepositoryConflictError(
      expected,
      failure.currentRevision ?? failure.safeParams?.actual_revision ?? null,
    );
  }
  throw error;
}

function isDefiniteRejection(error: unknown): boolean {
  const code = (error as { code?: unknown })?.code;
  return (
    typeof code === "string" &&
    ((code.startsWith("notebook.") &&
      code !== "notebook.storage_unavailable") ||
      code === "identity.authentication_required" ||
      code === "remote.request_context_changed")
  );
}

function legacyDocument(value: unknown): NotebookDocument {
  const kind = value && typeof value === "object" ? (value as { kind?: unknown }).kind : undefined;
  if (isOfficeKind(kind)) throw new Error("notebook.office_document_requires_office_owner");
  if (kind !== undefined && kind !== "paged" && kind !== "canvas") throw new Error("notebook.unknown_document_kind");
  return validateDocument(value);
}

export class NotebookRepository implements NotebookRepositoryPort {
  private readonly templateRevisions = new Map<string, number>();
  readonly scopeKey: string;
  readonly office: NotebookOfficeRepository;

  private constructor(
    private readonly port: NotebookNativePort,
    readonly scopeToken: NotebookScopeToken,
    maxDocumentBytes: number,
  ) {
    this.scopeKey = `${scopeToken.owner_person_id}:${scopeToken.workspace_id}:${scopeToken.auth_epoch}`;
    this.office = new NotebookOfficeRepository(
      { ownerId: scopeToken.owner_person_id, workspaceId: scopeToken.workspace_id },
      (command, payload) => this.invoke(command, payload), () => this.listSummaries(), maxDocumentBytes,
    );
  }

  static async open(port: NotebookNativePort): Promise<NotebookRepository> {
    const result = await port.invoke<NotebookInspectResult>(
      "notebook.inspect",
      {},
    );
    if (
      result.store_version !== 2 ||
      !Number.isSafeInteger(result.max_document_bytes) || result.max_document_bytes < 1 || result.max_document_bytes > 33_554_432 ||
      !result.scope_token?.owner_person_id ||
      !result.scope_token.workspace_id ||
      !result.scope_token.auth_epoch
    ) {
      throw new Error("notebook.invalid_store_response");
    }
    return new NotebookRepository(
      port,
      Object.freeze({ ...result.scope_token }),
      result.max_document_bytes,
    );
  }

  private invoke<T>(command: string, payload: object): Promise<T> {
    return this.port.invoke<T>(command, {
      ...payload,
      scope_token: this.scopeToken,
    });
  }

  async list(): Promise<NotebookDocument[]> {
    const documents: NotebookDocument[] = [];
    for (const row of await this.listSummaries()) {
      if (isOfficeKind(row.kind)) continue;
      if (row.kind !== "paged" && row.kind !== "canvas") throw new Error("notebook.unknown_document_kind");
      const document = await this.load(row.id);
      if (document) documents.push(document);
    }
    return documents.sort((left, right) => right.updatedAt.localeCompare(left.updatedAt) || left.id.localeCompare(right.id));
  }

  async listSummaries(): Promise<NotebookDocumentSummary[]> {
    const summaries: NotebookDocumentSummary[] = [];
    const seen = new Set<string>();
    let after: string | null = null;
    do {
      const result: NotebookListResult = await this.invoke("notebook.list", {
        after_id: after,
        limit: 50,
      });
      for (const row of result.documents) {
        if (seen.has(row.id))
          throw new Error("notebook.invalid_catalog_response");
        seen.add(row.id);
        if (row.kind !== "paged" && row.kind !== "canvas" && !isOfficeKind(row.kind)) throw new Error("notebook.unknown_document_kind");
        summaries.push(row);
      }
      if (
        result.next_after_id !== null &&
        (result.next_after_id === after || !seen.has(result.next_after_id))
      )
        throw new Error("notebook.invalid_catalog_cursor");
      after = result.next_after_id;
    } while (after !== null);
    return summaries;
  }

  async load(id: string): Promise<NotebookDocument | null> {
    const value = await this.invoke<unknown>("notebook.get", {
      document_id: id,
    });
    if (value === null) return null;
    const document = legacyDocument(value);
    if (document.id !== id)
      throw new Error("notebook.invalid_document_response");
    return document;
  }

  async save(
    document: NotebookDocument,
    expectedRevision: number | null,
    options: SaveOptions = {},
  ): Promise<NotebookDocument> {
    const detached = legacyDocument(document);
    const operationId = options.operationId ?? notebookOperationId();
    const payload = {
      operation_id: operationId,
      document_id: detached.id,
      expected_revision: expectedRevision,
      document: detached,
      draft_id: options.draftId ?? null,
      draft_generation: options.draftGeneration ?? null,
    };
    let result: NotebookCommitResult;
    try {
      result = await this.invoke("notebook.commit", payload);
    } catch (error) {
      if (isDefiniteRejection(error)) return conflict(error, expectedRevision);
      // A lost response is not evidence of a failed write. Query its durable receipt.
      try {
        const recovered = await this.invoke<NotebookCommitResult | null>(
          "notebook.operation_get",
          { operation_id: operationId },
        );
        if (!recovered) throw new RepositoryUncertainError(operationId, error);
        result = recovered;
      } catch (recoveryError) {
        if (recoveryError instanceof RepositoryUncertainError)
          throw recoveryError;
        throw new RepositoryUncertainError(operationId, recoveryError);
      }
    }
    const saved = legacyDocument(result.document);
    if (
      result.receipt.operation_id !== operationId ||
      result.receipt.document_id !== detached.id ||
      saved.id !== detached.id ||
      result.receipt.revision !== saved.revision
    ) {
      throw new RepositoryUncertainError(
        operationId,
        new Error("notebook.invalid_commit_receipt"),
      );
    }
    return saved;
  }

  async checkpoints(instanceId: string): Promise<NotebookCheckpoint[]> {
    const values = await this.invoke<NotebookCheckpoint[]>(
      "notebook.checkpoint_get",
      { instance_id: instanceId },
    );
    return values.filter((value) => !value.document || typeof value.document !== "object" || !isOfficeKind((value.document as { kind?: unknown }).kind)).map((value) => ({
      ...value,
      document: legacyDocument(value.document),
    }));
  }

  async checkpoint(input: CheckpointInput): Promise<NotebookCheckpoint> {
    return this.invoke("notebook.checkpoint_put", {
      instance_id: input.instanceId,
      draft_id: input.draftId,
      document_id: input.document.id,
      expected_checkpoint_revision: input.expectedCheckpointRevision,
      base_revision: input.baseRevision,
      generation: input.generation,
      document: legacyDocument(input.document),
    });
  }

  async readTemplates(): Promise<TemplateReadReport> {
    const rows = await this.invoke<NotebookTemplateRecord[]>(
      "notebook.templates_list",
      {},
    );
    const report: TemplateReadReport = { templates: [], warnings: [] };
    for (const row of rows) {
      try {
        const template = validateTemplate(row.template);
        if (
          template.id !== row.id ||
          !Number.isSafeInteger(row.revision) ||
          row.revision < 1
        )
          throw new Error("Invalid template receipt.");
        this.templateRevisions.set(template.id, row.revision);
        report.templates.push(template);
      } catch (error) {
        report.warnings.push(
          `Template ${row.id} was not loaded. Stored data was left unchanged. ${String(error)}`,
        );
      }
    }
    report.templates.sort(
      (left, right) =>
        right.createdAt.localeCompare(left.createdAt) ||
        left.id.localeCompare(right.id),
    );
    return report;
  }

  async saveTemplate(template: PageTemplate): Promise<PageTemplate> {
    const detached = validateTemplate(template);
    const expected = this.templateRevisions.get(detached.id) ?? null;
    try {
      const result = await this.invoke<NotebookTemplateRecord>(
        "notebook.template_commit",
        {
          operation_id: notebookOperationId(),
          template_id: detached.id,
          expected_revision: expected,
          template: detached,
        },
      );
      const saved = validateTemplate(result.template);
      this.templateRevisions.set(saved.id, result.revision);
      return saved;
    } catch (error) {
      return conflict(error, expected);
    }
  }

  async deleteTemplate(id: string): Promise<void> {
    const expected = this.templateRevisions.get(id);
    if (expected === undefined)
      throw new Error("notebook.template_revision_required");
    try {
      await this.invoke("notebook.template_delete", {
        operation_id: notebookOperationId(),
        template_id: id,
        expected_revision: expected,
      });
      this.templateRevisions.delete(id);
    } catch (error) {
      conflict(error, expected);
    }
  }
}

export { clone };
