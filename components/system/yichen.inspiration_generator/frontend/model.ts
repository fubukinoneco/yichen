import type { ComponentWorkbenchAssetBinding } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";

export const SESSION_CACHE_LIMIT_BYTES = 4 * 1024 * 1024;

export type ComponentPhase =
  | "setup"
  | "generating"
  | "stopping"
  | "results"
  | "combine"
  | "completed"
  | "completed_with_failures"
  | "stopped";

export type RoundStatus =
  | "planned"
  | "running"
  | "accepted"
  | "rejected"
  | "validation_failed"
  | "failed"
  | "stopped";

export type RowStatus = "pending" | "valid" | "rejected" | "failed";
export type InspirationViewStage = "setup" | "results" | "combine";

export type RichTextPart =
  | { kind: "text"; text: string }
  | {
      kind: "image";
      asset_ref: string;
      binding: ComponentWorkbenchAssetBinding;
      alt: string;
    }
  | {
      kind: "image";
      dataUrl: string;
      alt: string;
      legacy_inline: true;
    };

export interface RichDocument {
  parts: RichTextPart[];
}

export interface RowEntry {
  row_entry_id: string;
  label: string;
  description: string;
  order: number;
}

export interface RowAxis {
  axis_id: string;
  label: string;
  entries: RowEntry[];
}

export interface GenerationField {
  field_id: string;
  label: string;
  explanation: RichDocument;
  required: boolean;
  max_length: number;
  order: number;
}

export interface TemplateDefinition {
  schema_version: "1";
  template_id: string;
  template_revision: number;
  name: string;
  task_instruction: string;
  row_axis: RowAxis;
  fields: GenerationField[];
  combination_pattern: string;
  built_in?: boolean;
}

export interface ValidationIssue {
  code:
    | "invalid_json"
    | "root_shape"
    | "identity_mismatch"
    | "row_count"
    | "missing_row"
    | "duplicate_row"
    | "unknown_row"
    | "row_shape"
    | "field_set"
    | "missing_field"
    | "unknown_field"
    | "value_type"
    | "combination_invalid"
    | "result_too_large";
  message: string;
  row_entry_id?: string;
  field_id?: string;
}

export interface GeneratedRow {
  round_id: string;
  round_index: number;
  row_entry_id: string;
  candidate_revision: number;
  values: Record<string, string>;
  combined_text: string;
  status: RowStatus;
  rejection_reason?: string;
  rejected_history?: Array<{
    candidate_revision: number;
    values: Record<string, string>;
    combined_text: string;
    reason: string;
  }>;
}

export interface RoundAttempt {
  attempt_index: number;
  kind: "generation";
  external_task_ref: string;
  execution_ref?: string;
  business_object_id: string;
  source_revision: number;
  status:
    | "submitted"
    | "pending"
    | "succeeded"
    | "interrupted"
    | "failed"
    | "cancelled"
    | "invalid";
  validation_codes?: string[];
}

export interface RoundState {
  round_id: string;
  round_index: number;
  status: RoundStatus;
  attempts: RoundAttempt[];
  attempt_history: RoundAttempt[][];
  rows: GeneratedRow[];
  rejected_rows: GeneratedRow[];
  candidate_revisions: Record<string, number>;
  last_error?: string;
}

export interface GenerationSession {
  schema_version: "1";
  generation_session_id: string;
  template: TemplateDefinition;
  extra_prompt: RichDocument;
  target_rounds: number;
  phase: ComponentPhase;
  stop_requested: boolean;
  cache_limit_reached: boolean;
  rounds: RoundState[];
  last_error?: string;
  created_at: string;
  updated_at: string;
}

export type DeliveryValidationOutcome =
  | "not_started"
  | "not_applicable"
  | "valid"
  | "invalid"
  | "capacity_rejected"
  | "unresolved";

export interface DeliveryTimingSummary {
  execution_ref: string;
  terminal_first_observed_at: string | null;
  poll_count: number;
  pull_started_at: string | null;
  pull_completed_at: string | null;
  pull_retry_count: number;
  validation_outcome: DeliveryValidationOutcome;
  result_state_committed_at: string | null;
  result_state_emitted_at: string | null;
  ack_started_at: string | null;
  ack_completed_at: string | null;
  ack_retry_count: number;
  ack_committed: boolean;
}

export interface ComponentSnapshot {
  template: TemplateDefinition;
  extra_prompt: RichDocument;
  rounds_input: number;
  session: GenerationSession | null;
  active_execution_ref: string | null;
  delivery_timing: DeliveryTimingSummary | null;
  reattach_required_asset_ids: string[];
}

export function cloneDeliveryTiming(
  timing: DeliveryTimingSummary | null,
): DeliveryTimingSummary | null {
  return timing ? { ...timing } : null;
}

export interface InspirationViewState {
  draft: TemplateDefinition;
  extra_prompt: RichDocument;
  rounds_input: number;
  stage: InspirationViewStage;
  template_library: TemplateDefinition[];
  selected_template_id: string;
}

export type SharedInspirationDraft = Omit<InspirationViewState, "stage">;

export function sharedInspirationDraft({ stage: _stage, ...draft }: InspirationViewState): SharedInspirationDraft {
  return draft;
}

export function inspirationContentFingerprint(value: object): string {
  // The native document can reorder object members, but list order is data.
  return JSON.stringify(value, (_key, node: unknown) => {
    if (node === null || typeof node !== "object" || Array.isArray(node)) return node;
    return Object.fromEntries(Object.entries(node).sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0));
  });
}

export interface InspirationInstanceStatePort {
  getViewState(): InspirationViewState;
  updateViewState(state: InspirationViewState, expectedDraftRevision?: number, writer?: symbol, proof?: string): void | Promise<number>;
  trackDraftWrite?(writer: symbol, pending: Promise<void>): void;
  refreshDraft?(): Promise<void>;
  releaseDraftWriter?(writer: symbol): void;
  getDraftRevision?(): number;
  subscribeBusinessDraft?: true;
  subscribeDraft?(listener: (state: InspirationViewState, revision: number) => void): () => void;
  runOwned?(operation: () => Promise<void>, projectionAdmission?: () => Promise<string>): Promise<void>;
  refreshOriginal?: (() => Promise<void>) | undefined;
  getContentRevision(): number;
  markExported(expectedContentRevision: number): void;
}

export interface CombinedRecord {
  round_id: string;
  round_index: number;
  row_entry_id: string;
  row_label: string;
  values: Record<string, string>;
  combined_text: string;
}

export interface IdFactory {
  next(prefix: string): string;
}

let localIdCounter = 0;

export const localIdFactory: IdFactory = {
  next(prefix) {
    localIdCounter += 1;
    return `${prefix}_${Date.now().toString(36)}_${localIdCounter.toString(36)}`;
  },
};

export const emptyRichDocument = (): RichDocument => ({
  parts: [{ kind: "text", text: "" }],
});

export const textDocument = (text: string): RichDocument => ({
  parts: [{ kind: "text", text }],
});

export function cloneRichDocument(richDocument: RichDocument): RichDocument {
  return {
    parts: richDocument.parts.map((part) => {
      if (part.kind === "text") return { ...part };
      if ("binding" in part) {
        return {
          ...part,
          binding: {
            ...part.binding,
            handle: { ...part.binding.handle },
          },
        };
      }
      return { ...part, legacy_inline: true };
    }),
  };
}

export function cloneTemplate(
  template: TemplateDefinition,
): TemplateDefinition {
  return {
    ...template,
    row_axis: {
      ...template.row_axis,
      entries: template.row_axis.entries.map((entry) => ({ ...entry })),
    },
    fields: template.fields.map((field) => ({
      ...field,
      explanation: cloneRichDocument(field.explanation),
    })),
  };
}

export function cloneRoundAttempt(attempt: RoundAttempt): RoundAttempt {
  const { validation_codes: validationCodes, ...base } = attempt;
  return {
    ...base,
    ...(validationCodes ? { validation_codes: [...validationCodes] } : {}),
  };
}

function cloneGeneratedRow(row: GeneratedRow): GeneratedRow {
  const { rejected_history: rejectedHistory, ...base } = row;
  return {
    ...base,
    values: { ...row.values },
    ...(rejectedHistory
      ? {
          rejected_history: rejectedHistory.map((item) => ({
            ...item,
            values: { ...item.values },
          })),
        }
      : {}),
  };
}

export function cloneSession(session: GenerationSession): GenerationSession {
  return {
    ...session,
    template: cloneTemplate(session.template),
    extra_prompt: cloneRichDocument(session.extra_prompt),
    rounds: session.rounds.map((round) => ({
      ...round,
      attempts: round.attempts.map(cloneRoundAttempt),
      attempt_history: round.attempt_history.map((attemptGroup) =>
        attemptGroup.map(cloneRoundAttempt),
      ),
      rows: round.rows.map(cloneGeneratedRow),
      rejected_rows: round.rejected_rows.map(cloneGeneratedRow),
      candidate_revisions: { ...round.candidate_revisions },
    })),
  };
}

export function cloneViewState(
  state: InspirationViewState,
): InspirationViewState {
  return {
    draft: cloneTemplate(state.draft),
    extra_prompt: cloneRichDocument(state.extra_prompt),
    rounds_input: state.rounds_input,
    stage: state.stage,
    template_library: state.template_library.map(cloneTemplate),
    selected_template_id: state.selected_template_id,
  };
}

export function sortRowEntries(axis: RowAxis): RowEntry[] {
  return [...axis.entries].sort((left, right) => left.order - right.order);
}

export function sortFields(fields: GenerationField[]): GenerationField[] {
  return [...fields].sort((left, right) => left.order - right.order);
}

export function isPositiveFiniteInteger(value: number): boolean {
  return Number.isSafeInteger(value) && Number.isFinite(value) && value > 0;
}

export function containsControlCharacter(value: string): boolean {
  for (const character of value) {
    const codePoint = character.codePointAt(0) ?? 0;
    if (
      codePoint <= 0x08 ||
      codePoint === 0x0b ||
      codePoint === 0x0c ||
      (codePoint >= 0x0e && codePoint <= 0x1f) ||
      codePoint === 0x7f
    ) {
      return true;
    }
  }
  return false;
}

export function recordValue<T>(
  record: Readonly<Record<string, T>>,
  key: string,
): T | undefined {
  return new Map(Object.entries(record)).get(key);
}

export function recordWithValue<T>(
  record: Readonly<Record<string, T>>,
  key: string,
  value: T,
): Record<string, T> {
  return Object.fromEntries([...Object.entries(record), [key, value]]);
}

export function richDocumentToPlainText(richDocument: RichDocument): string {
  return richDocument.parts
    .filter((part) => part.kind === "text")
    .map((part) => part.text)
    .join("");
}
