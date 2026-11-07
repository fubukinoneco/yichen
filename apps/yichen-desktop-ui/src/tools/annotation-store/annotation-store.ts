import { invokeDesktopCommand } from "../../platform/ipc-client.js";

const LIST_COMMAND = "annotation_store.list";
const UPSERT_COMMAND = "annotation_store.upsert";
const DELETE_COMMAND = "annotation_store.delete";
export const ANNOTATION_STORE_MAX_BODY_CHARS = 8_192;
export const ANNOTATION_STORE_MAX_PAGE_SIZE = 50;

export type AnnotationAnchor = Readonly<{
  version: 1;
  kind: "page" | "section" | "offset" | "time";
  index: number;
}>;

export type AnnotationRecordType = "note" | "bookmark";

export type AnnotationRecord = Readonly<{
  record_id: string;
  record_type: AnnotationRecordType;
  anchor: AnnotationAnchor;
  body: string;
  created_at_unix_ms: number;
  updated_at_unix_ms: number;
  revision: number;
  deleted_at_unix_ms: number | null;
}>;

export type AnnotationPage = Readonly<{
  records: ReadonlyArray<AnnotationRecord>;
  next_cursor: string | null;
}>;

export type AnnotationScope = Readonly<{
  componentId: string;
  instanceId: string;
  object?: AnnotationObjectScope;
}>;

export type AnnotationObjectScope = Readonly<{
  kind: "reader_document_sha256" | "video_content_sha256";
  sha256: string;
}>;

export type AnnotationListOptions = Readonly<{
  cursor?: string | null;
  limit?: number;
  includeDeleted?: boolean;
}>;

export type AnnotationUpsertInput = Readonly<{
  mutationId: string;
  expectedRevision: number;
  recordId: string;
  recordType: AnnotationRecordType;
  anchor: AnnotationAnchor;
  body: string;
}>;

export type AnnotationDeleteInput = Readonly<{
  mutationId: string;
  expectedRevision: number;
  recordId: string;
}>;

export type AnnotationStoreHandle = Readonly<{
  durability: "persistent";
  objectScopeRequired?: true;
  list(options?: AnnotationListOptions): Promise<AnnotationPage>;
  upsert(input: AnnotationUpsertInput): Promise<AnnotationRecord>;
  deleteRecord(input: AnnotationDeleteInput): Promise<AnnotationRecord>;
}>;

export function createAnnotationStore(
  candidate: AnnotationScope,
): AnnotationStoreHandle {
  validateScope(candidate);
  const object =
    candidate.object === undefined
      ? undefined
      : Object.freeze({
          kind: candidate.object.kind,
          sha256: candidate.object.sha256,
        });
  const scope = Object.freeze({
    componentId: candidate.componentId,
    instanceId: candidate.instanceId,
  });
  const objectScopeRequired = scope.componentId === "yichen.reader";
  const requireObject = () => {
    if (objectScopeRequired && object === undefined) {
      throw new Error("annotation_store.object_not_ready");
    }
  };
  return Object.freeze({
    durability: "persistent" as const,
    ...(objectScopeRequired ? { objectScopeRequired: true as const } : {}),
    list: (options: AnnotationListOptions = {}) => {
      const limit = options.limit ?? ANNOTATION_STORE_MAX_PAGE_SIZE;
      if (
        !Number.isSafeInteger(limit) ||
        limit < 1 ||
        limit > ANNOTATION_STORE_MAX_PAGE_SIZE ||
        (options.cursor !== undefined &&
          options.cursor !== null &&
          !/^\d{1,8}$/u.test(options.cursor))
      ) {
        return Promise.reject(new Error("annotation_store.page_invalid"));
      }
      requireObject();
      return invokeDesktopCommand<unknown, AnnotationPage>(
        "annotation_store_list",
        LIST_COMMAND,
        {
          component_id: scope.componentId,
          instance_id: scope.instanceId,
          ...(object === undefined ? {} : { object }),
          cursor: options.cursor ?? null,
          limit,
          include_deleted: options.includeDeleted ?? false,
        },
      );
    },
    upsert: (input: AnnotationUpsertInput) => {
      validateUpsert(input);
      requireObject();
      return invokeDesktopCommand<unknown, AnnotationRecord>(
        "annotation_store_upsert",
        UPSERT_COMMAND,
        {
          component_id: scope.componentId,
          instance_id: scope.instanceId,
          ...(object === undefined ? {} : { object }),
          mutation_id: input.mutationId,
          expected_revision: input.expectedRevision,
          record_id: input.recordId,
          record_type: input.recordType,
          anchor: input.anchor,
          body: input.body,
        },
      );
    },
    deleteRecord: (input: AnnotationDeleteInput) => {
      validateId(input.mutationId);
      validateId(input.recordId);
      validateRevision(input.expectedRevision, false);
      requireObject();
      return invokeDesktopCommand<unknown, AnnotationRecord>(
        "annotation_store_delete",
        DELETE_COMMAND,
        {
          component_id: scope.componentId,
          instance_id: scope.instanceId,
          ...(object === undefined ? {} : { object }),
          mutation_id: input.mutationId,
          expected_revision: input.expectedRevision,
          record_id: input.recordId,
        },
      );
    },
  });
}

function validateScope(scope: AnnotationScope): void {
  if (
    !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/u.test(scope.componentId) ||
    !validId(scope.instanceId)
  ) {
    throw new Error("annotation_store.scope_invalid");
  }
  const object = scope.object;
  if (
    object !== undefined &&
    (object === null ||
      !/^[0-9a-f]{64}$/u.test(object.sha256) ||
      !(
        (scope.componentId === "yichen.reader" &&
          object.kind === "reader_document_sha256") ||
        (scope.componentId === "yichen.video_player" &&
          object.kind === "video_content_sha256")
      ))
  ) {
    throw new Error("annotation_store.object_invalid");
  }
}

function validateUpsert(input: AnnotationUpsertInput): void {
  validateId(input.mutationId);
  validateId(input.recordId);
  validateRevision(input.expectedRevision, true);
  if (
    !["note", "bookmark"].includes(input.recordType) ||
    Array.from(input.body).length > ANNOTATION_STORE_MAX_BODY_CHARS ||
    input.body.includes("\0")
  ) {
    throw new Error("annotation_store.record_invalid");
  }
  validateAnchor(input.anchor);
}

function validateAnchor(anchor: AnnotationAnchor): void {
  if (
    anchor.version !== 1 ||
    !["page", "section", "offset", "time"].includes(anchor.kind) ||
    !Number.isSafeInteger(anchor.index) ||
    anchor.index < 0 ||
    anchor.index > 4_294_967_295
  ) {
    throw new Error("annotation_store.anchor_invalid");
  }
}

function validateRevision(value: number, allowZero: boolean): void {
  if (
    !Number.isSafeInteger(value) ||
    value < (allowZero ? 0 : 1) ||
    value > Number.MAX_SAFE_INTEGER
  ) {
    throw new Error("annotation_store.revision_invalid");
  }
}

function validateId(value: string): void {
  if (!validId(value)) throw new Error("annotation_store.identifier_invalid");
}

function validId(value: string): boolean {
  return /^[A-Za-z0-9._:-]{1,128}$/u.test(value);
}
