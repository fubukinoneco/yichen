export type ContentIndexValue =
  | null
  | boolean
  | number
  | string
  | readonly ContentIndexValue[]
  | Readonly<{ [name: string]: ContentIndexValue }>;

export type ContentIndexValues = Readonly<Record<string, ContentIndexValue>>;

export type ContentIndexTarget = Readonly<{
  entry_id: string;
  resource_id: number;
  item_id: string;
}>;

export type ContentIndexDefinition = Readonly<{
  revision: string;
  templates: readonly Readonly<{
    id: string;
    label: string;
    browse?: string;
  }>[];
  fields: readonly ContentIndexField[];
  legacyTemplates?: readonly Readonly<{ id: string; label: string }>[];
  legacyFields?: readonly ContentIndexField[];
}>;

export type ContentIndexField = Readonly<{
  id: string;
  label: string;
  template: string;
  format: string;
  group: string;
  summary: string;
  options: readonly string[];
  meaning: string;
  required?: boolean;
  allowBlank?: boolean;
  when?: Readonly<{ field: string; any: readonly string[] }>;
}>;

export type ContentSourceReference = Readonly<{
  relative_ref: string;
  kind?: string | null;
  source_fragment?: string | null;
}>;

export type ContentSourceDocument = Readonly<{
  relative_ref: string;
  text: string;
  metadata: Readonly<Record<string, unknown>>;
}>;

export type ContentIndexCandidate = Readonly<{
  execution_ref: string;
  values: ContentIndexValues;
  references: readonly ContentSourceReference[];
  stale: boolean;
}>;

export type ContentIndexView = Readonly<{
  values: ContentIndexValues;
  references: readonly ContentSourceReference[];
  candidate: ContentIndexCandidate | null;
  source_directory: string | null;
  credential_revision: number;
  published: boolean;
  active_execution_ref?: string;
}>;

export type ContentIndexTaskState = Readonly<{
  phase: string;
  error_code?: string | null;
  next_execution_ref?: string;
  error_detail?: string | null;
}>;

export type ContentIndexAttempt = Readonly<{
  target: ContentIndexTarget;
  force: boolean;
}>;
export type ContentReviewSelection = Readonly<{
  target: ContentIndexTarget;
  executionRef: string;
  edits?: ContentIndexValues;
}>;
export type ContentQueueReceipt = Readonly<{
  queued: number;
  skipped: number;
  packages: number;
}>;
export type ContentPromptTarget = Omit<ContentIndexTarget, "item_id"> &
  Readonly<{ item_id: string | null }>;
export type WikiSite = Readonly<{ name: string; domain: string }>;

export type ContentOriginalAction = Readonly<{
  runRef: string;
  entryId: string;
  resourceId: number;
}> &
  (
    | Readonly<{ kind: "reconcile"; executionRef: string }>
    | Readonly<{ kind: "history"; executionRef: string | null }>
  );

export type ObservedContentTask = Readonly<{
  target: ContentIndexTarget;
  executionRef: string | null;
  phase: string;
  error: string | null;
  queue: boolean;
  loanReleased?: boolean;
  originals?: readonly ContentOriginalAction[];
}>;
export type ContentTaskObservations = Readonly<
  Record<string, ObservedContentTask>
>;

export interface ResourceContentIndexPort {
  definition(): Promise<ContentIndexDefinition>;
  loadPackage(
    entryId: string,
  ): Promise<Readonly<Record<string, ContentIndexView>>>;
  load?(target: ContentIndexTarget): Promise<ContentIndexView>;
  refresh(target: ContentIndexTarget): Promise<ContentIndexView>;
  refreshPackage?(
    entryId: string,
  ): Promise<Readonly<Record<string, ContentIndexView>>>;
  open(
    target: ContentIndexTarget,
    relativeRef: string,
  ): Promise<ContentSourceDocument>;
  approve(
    target: ContentIndexTarget,
    executionRef: string,
    edits?: ContentIndexValues,
  ): Promise<ContentIndexView>;
  discard?(
    target: ContentIndexTarget,
    executionRef: string,
  ): Promise<ContentIndexView>;
  status?(
    target: ContentIndexTarget,
    executionRef: string,
  ): Promise<ContentIndexTaskState>;
  activities?(): Promise<ContentTaskObservations>;
  actOnOriginal?(action: ContentOriginalAction): Promise<void>;
  startMixedBatch?(
    rows: readonly ContentIndexAttempt[],
  ): Promise<ContentQueueReceipt>;
  reindexReview?(
    rows: readonly ContentReviewSelection[],
  ): Promise<ContentQueueReceipt>;
  settings?(): Promise<unknown>;
  saveInformationPreference?(
    expectedRevision: number,
    text: string,
  ): Promise<unknown>;
  saveWikiAllowlist?(
    expectedRevision: number,
    sites: readonly WikiSite[],
  ): Promise<unknown>;
  extraPrompt?(target: ContentPromptTarget): Promise<string>;
  saveExtraPrompt?(
    target: ContentPromptTarget,
    expectedText: string,
    text: string,
  ): Promise<string>;
  readonly unavailableReason?: string;
}

export const isContentObject = (
  value: unknown,
): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

export const isContentExecutionRef = (value: unknown): value is string =>
  typeof value === "string" && /^task:[0-9a-f]{64}$/u.test(value);

export const contentPromptValid = (text: string) =>
  !text.includes("\0") && new TextEncoder().encode(text).length <= 8 * 1024;

export const contentIndexTargetKey = (target: ContentIndexTarget) =>
  JSON.stringify([target.entry_id, target.resource_id, target.item_id]);

export type ContentCellState =
  | "provided"
  | "not-available"
  | "unfilled"
  | "blank";

function isEmptyCellValue(value: ContentIndexValue | undefined): boolean {
  return (
    value == null ||
    (typeof value === "string" && value.trim() === "") ||
    (isContentRecord(value) && Object.keys(value).length === 0)
  );
}

export function contentCellState(
  values: ContentIndexValues,
  field: string,
): ContentCellState {
  if (!Object.hasOwn(values, field)) return "unfilled";
  const value = values[field];
  const entries = (Array.isArray(value) ? value : [value]).filter(
    (part) => !isEmptyCellValue(part),
  );
  if (!entries.length) return "blank";
  if (
    entries.every(
      (part) => typeof part === "string" && contentSearchKey(part) === "暂无",
    )
  ) {
    return "not-available";
  }
  return "provided";
}

function contentTemplateId(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
) {
  const field = definition.fields.find(
    (candidate) =>
      candidate.summary === "template" && candidate.template === "*",
  );
  const value = field === undefined ? undefined : values[field.id];
  return typeof value === "string" ? value : null;
}

export function contentFields(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
): ContentIndexField[] {
  const template = contentTemplateId(definition, values);
  const applicable = new Map<string, ContentIndexField>();
  const fields = definition.legacyTemplates?.some(({ id }) => id === template)
    ? [...definition.fields, ...(definition.legacyFields ?? [])]
    : definition.fields;
  for (const field of fields) {
    if (field.template !== "*" && field.template !== template) continue;
    if (
      field.when &&
      !field.when.any.includes(String(values[field.when.field] ?? ""))
    )
      continue;
    const old = applicable.get(field.id);
    if (old === undefined || old.template === "*")
      applicable.set(field.id, field);
  }
  return [...applicable.values()];
}

export function contentSummaryField(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
  role: "title" | "template" | "credits" | "intro",
): ContentIndexField | undefined {
  return contentFields(definition, values).find(
    (field) => field.summary === role,
  );
}

export function isContentRecord(
  value: ContentIndexValue | undefined,
): value is ContentIndexValues {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function contentUncertainty(
  value: ContentIndexValue | undefined,
): Readonly<{ note?: string }> | null {
  const sole = Array.isArray(value) && value.length === 1 ? value[0] : value;
  if (typeof sole === "string" && contentSearchKey(sole) === "待核实")
    return {};

  if (
    !isContentRecord(value) ||
    !Object.hasOwn(value, "decision") ||
    value.decision !== "accept_unknown"
  )
    return null;
  const size = Object.keys(value).length;
  if (size === 1) return {};
  return size === 2 &&
    Object.hasOwn(value, "note") &&
    typeof value.note === "string"
    ? { note: value.note }
    : null;
}

export function sameContentCell(
  a: ContentIndexValue | undefined,
  b: ContentIndexValue | undefined,
): boolean {
  if (a === b) return true;
  if (Array.isArray(a) && Array.isArray(b)) {
    return (
      a.length === b.length &&
      a.every((value, index) => sameContentCell(value, b[index]))
    );
  }
  if (!isContentRecord(a) || !isContentRecord(b)) return false;
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every(
      (key) => Object.hasOwn(b, key) && sameContentCell(a[key], b[key]),
    )
  );
}

export function contentCellText(value: ContentIndexValue | undefined): string {
  if (value === undefined || value === null) return "";
  if (Array.isArray(value))
    return value
      .map(contentCellText)
      .filter((part) => part !== "")
      .join("、");
  if (isContentRecord(value)) {
    const name = value.name ?? value.value;
    const label = value.role ?? value.relation ?? value.type;
    if (typeof name === "string")
      return typeof label === "string" && label !== ""
        ? `${label}：${name}`
        : name;
    return JSON.stringify(value);
  }
  return String(value);
}

export function retiredContentLabel(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
): string {
  const key = contentTemplateId(definition, values);
  const legacy = definition.legacyTemplates?.find(({ id }) => id === key);
  return legacy ? legacy.label + "（旧分类）" : "";
}

export function contentTemplateLabel(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
): string {
  const raw = contentTemplateId(definition, values);
  if (raw === null) return "";
  const active = definition.templates.find((template) => template.id === raw);
  return active?.label ?? (retiredContentLabel(definition, values) || raw);
}

export function contentTitle(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
  fallback: string,
): string {
  const field = contentSummaryField(definition, values, "title");
  const raw = field === undefined ? undefined : values[field.id];
  if (Array.isArray(raw)) {
    const first = raw.find(
      (name) =>
        (typeof name === "string" && name.trim() !== "") ||
        (isContentRecord(name) &&
          typeof name.name === "string" &&
          name.name.trim() !== ""),
    );
    if (isContentRecord(first) && typeof first.name === "string")
      return first.name;
    if (typeof first === "string" && first !== "暂无") return first;
  }
  return typeof raw === "string" && raw.trim() !== "" && raw !== "暂无"
    ? raw
    : fallback;
}

export function contentSearchKey(raw: string): string {
  return raw.normalize("NFKC").trim().toLowerCase().replace(/\s+/gu, " ");
}

export function contentFieldIsTag(field: ContentIndexField): boolean {
  return (
    field.id !== "kind" &&
    field.summary !== "template" &&
    (field.group === "tag" || field.format === "tags")
  );
}

export function contentTags(
  definition: ContentIndexDefinition,
  values: ContentIndexValues,
  applicability = values,
): string[] {
  const tags = new Map<string, string>();
  for (const field of contentFields(definition, applicability)) {
    const value = values[field.id];
    if (!contentFieldIsTag(field)) continue;
    for (const entry of Array.isArray(value) ? value : [value]) {
      if (typeof entry !== "string" && typeof entry !== "number") continue;
      const tag = String(entry).trim();
      const key = contentSearchKey(tag);
      if (key !== "" && key !== "暂无" && key !== "待核实" && !tags.has(key))
        tags.set(key, tag);
    }
  }
  return [...tags.values()];
}
