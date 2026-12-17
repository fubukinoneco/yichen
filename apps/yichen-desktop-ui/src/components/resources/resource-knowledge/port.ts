import {
  IndexWorkspaceError,
  invalidWorkspaceResponse,
  isRecord,
  publicCode,
  requestIndexWorkspace,
} from "../../../platform/resource-index-workspace-runtime.js";

export type KnowledgeSourceKind = "local" | "external";
export type KnowledgeSourceRef = Readonly<{
  kind: KnowledgeSourceKind;
  id: string;
}>;
export type KnowledgeSource = Readonly<{
  id: string;
  title: string;
  package_name?: string;
  kind: string;
  label?: string;
  supported: boolean;
  unsupported_reason?: string;
  has_standard_material?: boolean | null;
  learned: boolean;
}>;
export type KnowledgeEntryScope = "temporary" | "formal";
type KnowledgeField = Readonly<{
  key: string;
  label: string;
  description?: string;
  kind?: string;
  count?: number | null;
}>;
export type KnowledgeEntry = Readonly<{
  id: string;
  title: string;
  content: string;
  tags: readonly string[];
  revision?: number;
  pending?: boolean;
  custom_fields?: Readonly<Record<string, string | readonly string[]>>;
  field_schema_snapshot?: readonly KnowledgeField[];
}>;
export type KnowledgeTaskKind = "learn" | "internalize";
export type KnowledgeSourceResult = Readonly<{
  id: string;
  origin: KnowledgeSourceKind;
  status: "learned" | "failed" | "unconfirmed";
  reason?: string;
}>;
export type KnowledgeTask = Readonly<{
  id: string;
  kind: KnowledgeTaskKind;
  phase:
    | "queued"
    | "running"
    | "completed"
    | "failed"
    | "interrupted"
    | "unconfirmed";
  error?: string;
  source_results?: readonly KnowledgeSourceResult[];
  beichen_run_id?: string;
  beichen_phase?: string;
}>;
type Availability = Readonly<{
  state: "ready" | "unavailable";
  reason?: string;
}>;
export type KnowledgeSourceTable = Availability &
  Readonly<{ rows: readonly KnowledgeSource[] }>;
export type KnowledgeEntryTable = Availability &
  Readonly<{
    total: number;
    pending_count?: number;
  }>;
export type KnowledgeEntryPage =
  | Readonly<{
      state: "ready";
      entries: readonly KnowledgeEntry[];
      total: number;
      offset: number;
      next_offset: number | null;
    }>
  | Readonly<{ state: "unavailable"; reason?: string }>;
export type KnowledgeEntryRequest = Readonly<{
  scope: KnowledgeEntryScope;
  query: string;
  offset: number;
  limit: number;
}>;
export type KnowledgeWorkspace = Readonly<{
  sources: Readonly<Record<KnowledgeSourceKind, KnowledgeSourceTable>>;
  route: Availability & Readonly<{ kind?: "beichen" }>;
  temporary: KnowledgeEntryTable;
  formal: KnowledgeEntryTable;
  tasks: readonly KnowledgeTask[];
}>;

const invalid = () => new IndexWorkspaceError(invalidWorkspaceResponse);

function availableShape(value: unknown): value is Record<string, unknown> {
  return (
    isRecord(value) &&
    (value.state === "ready" || value.state === "unavailable")
  );
}

function count(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function strings(value: unknown): value is readonly string[] {
  return (
    Array.isArray(value) && value.every((part) => typeof part === "string")
  );
}

function fieldSchema(value: unknown): value is KnowledgeField {
  return (
    isRecord(value) &&
    typeof value.key === "string" &&
    typeof value.label === "string" &&
    (value.description === undefined ||
      typeof value.description === "string") &&
    (value.kind === undefined || typeof value.kind === "string") &&
    (value.count == null || count(value.count))
  );
}

function entry(value: unknown): value is KnowledgeEntry {
  return (
    isRecord(value) &&
    typeof value.id === "string" &&
    typeof value.title === "string" &&
    typeof value.content === "string" &&
    strings(value.tags) &&
    (value.revision === undefined || count(value.revision)) &&
    (value.pending === undefined || typeof value.pending === "boolean") &&
    (value.custom_fields === undefined ||
      (isRecord(value.custom_fields) &&
        Object.values(value.custom_fields).every(
          (field) => typeof field === "string" || strings(field),
        ))) &&
    (value.field_schema_snapshot === undefined ||
      (Array.isArray(value.field_schema_snapshot) &&
        value.field_schema_snapshot.every(fieldSchema)))
  );
}

function entryTable(value: unknown): KnowledgeEntryTable {
  if (!availableShape(value)) throw invalid();
  if (value.state === "unavailable") {
    const reason = publicCode(value.reason);
    return { state: "unavailable", total: 0, ...(reason ? { reason } : {}) };
  }
  const { total, pending_count } = value;
  if (
    !count(total) ||
    (pending_count !== undefined &&
      (!count(pending_count) || pending_count > total))
  )
    throw invalid();
  return {
    state: "ready",
    total,
    ...(pending_count !== undefined ? { pending_count } : {}),
  };
}

function source(value: unknown): value is KnowledgeSource {
  return (
    isRecord(value) &&
    typeof value.id === "string" &&
    typeof value.title === "string" &&
    typeof value.kind === "string" &&
    typeof value.supported === "boolean" &&
    (value.has_standard_material == null ||
      typeof value.has_standard_material === "boolean") &&
    typeof value.learned === "boolean"
  );
}

function sourceTable(value: unknown): KnowledgeSourceTable {
  if (
    !availableShape(value) ||
    !Array.isArray(value.rows) ||
    !value.rows.every(source)
  )
    throw invalid();
  const reason = publicCode(value.reason);
  return {
    state: value.state === "ready" ? "ready" : "unavailable",
    rows: value.rows,
    ...(reason ? { reason } : {}),
  };
}

const knowledgePhases = new Set([
  "queued",
  "running",
  "completed",
  "failed",
  "interrupted",
  "unconfirmed",
]);
function task(value: unknown): value is KnowledgeTask {
  return (
    isRecord(value) &&
    typeof value.id === "string" &&
    (value.kind === "learn" || value.kind === "internalize") &&
    typeof value.phase === "string" &&
    knowledgePhases.has(value.phase) &&
    (value.source_results == null ||
      (Array.isArray(value.source_results) &&
        value.source_results.every(
          (result) =>
            isRecord(result) &&
            typeof result.id === "string" &&
            (result.origin === "local" || result.origin === "external") &&
            (result.status === "learned" ||
              result.status === "failed" ||
              result.status === "unconfirmed"),
        )))
  );
}

export async function loadKnowledgeWorkspace(): Promise<KnowledgeWorkspace> {
  const data = await requestIndexWorkspace("knowledge_workspace_load", {
    include_entries: false,
  });
  if (
    !isRecord(data) ||
    !isRecord(data.sources) ||
    !availableShape(data.route) ||
    !Array.isArray(data.tasks) ||
    !data.tasks.every(task)
  )
    throw invalid();
  const reason = publicCode(data.route.reason);
  const beichen = data.route.kind === "beichen";
  return {
    sources: {
      local: sourceTable(data.sources.local),
      external: sourceTable(data.sources.external),
    },
    route: {
      state: data.route.state === "ready" && beichen ? "ready" : "unavailable",
      ...(beichen ? { kind: "beichen" } : {}),
      ...(reason ? { reason } : {}),
    },
    temporary: entryTable(data.temporary),
    formal: entryTable(data.formal),
    tasks: data.tasks,
  };
}

export async function readKnowledgeEntries(
  request: KnowledgeEntryRequest,
): Promise<KnowledgeEntryPage> {
  const data = await requestIndexWorkspace("knowledge_entries", request);
  if (!availableShape(data)) throw invalid();
  if (data.state === "unavailable") {
    const reason = publicCode(data.reason);
    return { state: "unavailable", ...(reason !== null ? { reason } : {}) };
  }
  const { entries, total, offset, next_offset } = data;
  if (
    !count(total) ||
    offset !== request.offset ||
    !Array.isArray(entries) ||
    !entries.every(entry) ||
    entries.length > Math.min(request.limit, Math.max(0, total - offset)) ||
    (entries.length === 0 && offset < total)
  ) {
    throw invalid();
  }
  const end = offset + entries.length;
  const expectedNext = end < total ? end : null;
  if (next_offset !== expectedNext) throw invalid();
  return { state: "ready", entries, total, offset, next_offset: expectedNext };
}

export async function startKnowledgeTask(
  kind: KnowledgeTaskKind,
  sources: readonly KnowledgeSourceRef[],
): Promise<string> {
  const data =
    kind === "learn"
      ? await requestIndexWorkspace("knowledge_learning_start", { sources })
      : await requestIndexWorkspace("knowledge_internalize_start");
  if (!isRecord(data) || typeof data.task_id !== "string" || !data.task_id) {
    throw invalid();
  }
  return data.task_id;
}

export function knowledgeDiagnostic(message: string, detail?: string): string {
  const code = publicCode(detail);
  return code === null ? message : `${message}（${code}）`;
}

export function isActiveKnowledgeTask(task: KnowledgeTask): boolean {
  return task.phase === "queued" || task.phase === "running";
}

export function knowledgeSourceKey(
  kind: KnowledgeSourceKind,
  id: string,
): string {
  return `${kind}:${id}`;
}
