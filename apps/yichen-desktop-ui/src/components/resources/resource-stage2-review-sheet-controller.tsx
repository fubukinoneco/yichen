import {
  AlertTriangle,
  Check,
  ExternalLink,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";

import type {
  ResourceManagerStage2ReviewApprovalRowResult,
  ResourceManagerStage2ReviewSheetRow,
  ResourceManagerStage2ReviewSheetSource,
  ResourceManagerStage2ReviewSourceInput,
  ResourceReviewDetail,
  ResourceStage2InformationReviewDraft,
  ResourceStage2InformationReviewField,
  ResourceStage2InformationReviewFieldDecision,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import type { ResourceManagerRuntimePort } from "../../platform/resource-manager-runtime.js";
import {
  acceptedFieldValues,
  DraftValueEditor,
  decisionForField,
  isHttpUrl,
  type ResourceStage2ReviewDetail,
  type ResourceStage2ReviewIssue,
  replacementSourceRefs,
  resourceStage2ReviewCellTone,
  resourceStage2ReviewSystemMessages,
  resourceStage2ReviewWorkingDraft,
  validateResourceStage2ReviewIssues,
} from "./resource-stage2-review-view.js";
import { RESOURCE_INFORMATION_INDEX_DISABLED_REASON } from "./resource-index-availability.js";
import "./resource-stage2-review-sheet-controller.css";
import { useResourceTablePages, WorkListPager } from "./index-workspace/work-list-controls.js";
import { ResourceTable } from "./resource-table.js";

export type SheetCellTarget = Readonly<{
  row: ResourceManagerStage2ReviewSheetRow;
  field: ResourceStage2InformationReviewField;
  decision: ResourceStage2InformationReviewFieldDecision;
  sources: ResourceManagerStage2ReviewSourceInput[];
}>;

type SheetViewProps = Readonly<{
  rows: readonly ResourceManagerStage2ReviewSheetRow[];
  truncated: boolean;
  loading: boolean;
  busy: boolean;
  readOnly?: boolean;
  loadError: string;
  cellErrors: Readonly<Record<string, string>>;
  approvalErrors: Readonly<Record<string, string>>;
  onReload: () => void | Promise<void>;
  onSaveCell: (
    row: ResourceManagerStage2ReviewSheetRow,
    decision: ResourceStage2InformationReviewFieldDecision,
    sources: readonly ResourceManagerStage2ReviewSourceInput[],
  ) => Promise<boolean>;
  onApprove: () => void | Promise<void>;
  onEditingChange?: (editing: boolean) => void;
}>;

export type ResourceStage2ReviewSheetControllerProps = Readonly<{
  runtime: ResourceManagerRuntimePort;
  readOnly?: boolean;
  onDirtyChange?: (dirty: boolean) => void;
  onMutation?: () => void | Promise<void>;
}>;

const cellKey = (sessionId: number, fieldId: string) =>
  `${sessionId}:${fieldId}`;

function runtimeErrorText(action: string, error: unknown): string {
  return error instanceof DesktopRuntimeError
    ? `${action}失败（${error.code}）`
    : `${action}失败`;
}

function approvalErrorText(code: string): string {
  const known: Readonly<Record<string, string>> = {
    "resource.stage2.review_has_red_cells": "仍有红色单元格，未批准。",
    "resource.stage2.source_stale": "第一阶段来源已变化，未批准。",
    "resource.stage2.source_artifact_missing": "来源记录缺失，未批准。",
    "resource.stage2.source_artifact_invalid": "来源记录损坏，未批准。",
    "resource.stage2.resource_missing": "资源包已不存在，未批准。",
    "resource.stage2.item_missing": "资源项已不存在，未批准。",
    "resource.stage2.publication_incomplete": "写入未完成，当前行仍保留。",
  };
  return known[code] ?? `批准失败（${code}）`;
}

export function resourceStage2SheetReviewDetail(
  row: ResourceManagerStage2ReviewSheetRow,
): ResourceStage2ReviewDetail | null {
  const review = row.review;
  const session = row.session;
  if (review === null || session === null) return null;
  const state = review.state;
  const detail: ResourceReviewDetail = {
    header: {
      review_id: String(review.review_id),
      owner_id: review.owner_id,
      resource_id: row.resource_id,
      item_id: row.item_id,
      stage: "stage2",
      payload_kind: "stage2_information",
      payload_ref: String(row.session_id),
      generation: session.generation,
      classification_id: session.classification_id,
      pipeline_id: session.pipeline_id,
      source_fence_sha256: session.source_schema_manifest_sha256,
      candidate_sha256: review.pending.output_manifest_sha256,
      state,
      revision: Math.max(1, review.pending_revision + review.draft_revision),
      pending_revision: review.pending_revision,
      draft_revision: review.draft_revision,
      decision_revision: 0,
      publication_revision: review.publishing === null ? 0 : 1,
      claimed_by: null,
      claim_expires_at_unix_ms: null,
      anomaly_flags: [],
      created_at_unix_ms: 1,
      updated_at_unix_ms: 1,
    },
    payload: {
      kind: "stage2_information",
      payload: {
        pending: review.pending,
        draft: review.draft,
      },
    },
  };
  return detail as ResourceStage2ReviewDetail;
}

function decisionForDraftField(
  draft: ResourceStage2InformationReviewDraft,
  field: ResourceStage2InformationReviewField,
): ResourceStage2InformationReviewFieldDecision {
  return (
    draft.field_decisions.find(
      (decision) => decision.field_id === field.field_id,
    ) ?? decisionForField(field)
  );
}

function activeSourceRefs(
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
): readonly string[] {
  if (decision.decision === "replace") return replacementSourceRefs(decision);
  if (decision.decision === "accept_candidate") {
    return field.candidate_source_refs ?? [];
  }
  return [];
}

function sourceInputsForCell(
  row: ResourceManagerStage2ReviewSheetRow,
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
): ResourceManagerStage2ReviewSourceInput[] {
  const refs = activeSourceRefs(field, decision);
  const projected = new Map(
    row.sources
      .filter((source) => source.field_id === field.field_id)
      .map((source) => [source.source_ref, source]),
  );
  return refs.flatMap((sourceRef) => {
    const source = projected.get(sourceRef);
    return source?.url === null || source?.url === undefined
      ? []
      : [{ url: source.url, title: source.title }];
  });
}

function fieldSourceIssues(
  row: ResourceManagerStage2ReviewSheetRow,
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
): ResourceStage2ReviewIssue[] {
  const projected = new Map(
    row.sources
      .filter((source) => source.field_id === field.field_id)
      .map((source) => [source.source_ref, source]),
  );
  return activeSourceRefs(field, decision).flatMap((sourceRef) => {
    const source = projected.get(sourceRef);
    if (source !== undefined && source.url !== null && source.error === null) {
      return [];
    }
    return [
      {
        scope: "decision" as const,
        code: "decision.source_unavailable",
        message:
          source?.error ??
          `${field.field_contract.display_name} 的来源无法读取。`,
        fieldId: field.field_id,
        control: "evidence" as const,
      },
    ];
  });
}

function rowReviewState(row: ResourceManagerStage2ReviewSheetRow) {
  const detail = resourceStage2SheetReviewDetail(row);
  if (detail === null) return null;
  const draft = resourceStage2ReviewWorkingDraft(detail);
  return { detail, draft };
}

function fieldToneAndIssues(
  row: ResourceManagerStage2ReviewSheetRow,
  field: ResourceStage2InformationReviewField,
  draft: ResourceStage2InformationReviewDraft,
  detail: ResourceStage2ReviewDetail,
  error: string,
) {
  const decision = decisionForDraftField(draft, field);
  const issues = [
    ...validateResourceStage2ReviewIssues(detail, draft),
    ...fieldSourceIssues(row, field, decision),
  ];
  if (error !== "") {
    issues.push({
      scope: "field",
      code: "field.save_failed",
      message: error,
      fieldId: field.field_id,
      control: "value",
    });
  }
  return {
    decision,
    issues,
    tone: resourceStage2ReviewCellTone(field, decision, issues),
  };
}

function rowSystemMessages(
  row: ResourceManagerStage2ReviewSheetRow,
  approvalError: string,
): string[] {
  const state = rowReviewState(row);
  const messages = [...row.system_errors];
  if (approvalError !== "") messages.push(approvalError);
  if (state !== null) {
    messages.push(
      ...resourceStage2ReviewSystemMessages(state.detail, state.draft),
    );
  }
  return [...new Set(messages.filter((message) => message.trim() !== ""))];
}

function resourceStage2SheetRowRedCellCount(
  row: ResourceManagerStage2ReviewSheetRow,
  cellErrors: Readonly<Record<string, string>>,
): number {
  const state = rowReviewState(row);
  if (state === null) return 1;
  let red = 0;
  for (const field of state.detail.payload.payload.pending.fields) {
    const result = fieldToneAndIssues(
      row,
      field,
      state.draft,
      state.detail,
      cellErrors[cellKey(row.session_id, field.field_id)] ?? "",
    );
    if (result.tone === "blocked") red += 1;
  }
  if (rowSystemMessages(row, "").length > 0) red += 1;
  return red;
}

export function resourceStage2SheetRedCellCount(
  rows: readonly ResourceManagerStage2ReviewSheetRow[],
  truncated: boolean,
  cellErrors: Readonly<Record<string, string>> = {},
): number {
  return rows.reduce(
    (red, row) => red + resourceStage2SheetRowRedCellCount(row, cellErrors),
    truncated ? 1 : 0,
  );
}

function valueSummary(values: readonly unknown[]): string {
  if (values.length === 0) return "空";
  return values
    .map((value) => (typeof value === "string" ? value : JSON.stringify(value)))
    .join("；");
}

type JsonObjectValue = Record<string, unknown>;

function isJsonObjectValue(value: unknown): value is JsonObjectValue {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseAtomicValue(raw: string, valueType: string): unknown {
  if (valueType === "integer" && /^-?\d+$/u.test(raw)) return Number(raw);
  if (
    valueType === "decimal" &&
    raw.trim() !== "" &&
    Number.isFinite(Number(raw))
  ) {
    return Number(raw);
  }
  if (valueType === "boolean") return raw === "true";
  return raw;
}

function StructuredJsonObjectEditor({
  field,
  decision,
  disabled,
  onChange,
}: Readonly<{
  field: ResourceStage2InformationReviewField;
  decision: ResourceStage2InformationReviewFieldDecision;
  disabled: boolean;
  onChange: (decision: ResourceStage2InformationReviewFieldDecision) => void;
}>) {
  const contract = field.field_contract.json_object_contract;
  if (contract === null) return null;
  const stored = decision.replacement_values.filter(isJsonObjectValue);
  const records =
    stored.length > 0
      ? stored
      : field.field_contract.cardinality === "single"
        ? [{}]
        : [];
  const updateRecords = (next: readonly JsonObjectValue[]) =>
    onChange({ ...decision, replacement_values: [...next] });
  const updateProperty = (
    recordIndex: number,
    propertyId: string,
    value: unknown,
    empty: boolean,
  ) => {
    updateRecords(
      records.map((record, index) => {
        if (index !== recordIndex) return record;
        const next = { ...record };
        if (empty) delete next[propertyId];
        else next[propertyId] = value;
        return next;
      }),
    );
  };
  return (
    <div className="stage2-sheet-object-editor">
      {records.map((record, recordIndex) => (
        <section
          className="stage2-sheet-object-record"
          key={String(recordIndex)}
        >
          {field.field_contract.cardinality === "multiple" ? (
            <header>
              <strong>记录 {recordIndex + 1}</strong>
              <button
                type="button"
                className="icon-button"
                aria-label={`删除记录 ${recordIndex + 1}`}
                disabled={disabled}
                onClick={() =>
                  updateRecords(
                    records.filter((_, index) => index !== recordIndex),
                  )
                }
                {...effectAttributes("press_feedback")}
              >
                <Trash2 aria-hidden="true" size={15} />
              </button>
            </header>
          ) : null}
          <div className="stage2-sheet-object-properties">
            {contract.properties.map((property) => {
              const label = `${property.display_name}${property.minimum_values > 0 ? " *" : ""}`;
              const ariaLabel = `${property.display_name} 第 ${recordIndex + 1} 条`;
              const controlId = `stage2-${field.field_id}-${recordIndex}-${property.property_id}`;
              const current = record[property.property_id];
              if (property.cardinality === "multiple") {
                const raw = Array.isArray(current)
                  ? current.map(String).join("\n")
                  : "";
                return (
                  <label
                    className="stage2-sheet-object-property"
                    key={property.property_id}
                  >
                    <span>{label}</span>
                    <textarea
                      value={raw}
                      aria-label={ariaLabel}
                      disabled={disabled}
                      onChange={(event) => {
                        const values = event.target.value
                          .split(/\r?\n/u)
                          .map((value) => value.trim())
                          .filter((value) => value !== "")
                          .map((value) =>
                            parseAtomicValue(value, property.value_type),
                          );
                        updateProperty(
                          recordIndex,
                          property.property_id,
                          values,
                          values.length === 0,
                        );
                      }}
                    />
                  </label>
                );
              }
              const raw = current === undefined ? "" : String(current);
              if (property.value_type === "boolean") {
                return (
                  <label
                    className="stage2-sheet-object-property"
                    key={property.property_id}
                  >
                    <span>{label}</span>
                    <select
                      value={raw}
                      aria-label={ariaLabel}
                      disabled={disabled}
                      onChange={(event) =>
                        updateProperty(
                          recordIndex,
                          property.property_id,
                          event.target.value === "true",
                          event.target.value === "",
                        )
                      }
                    >
                      <option value="">未填写</option>
                      <option value="true">是</option>
                      <option value="false">否</option>
                    </select>
                  </label>
                );
              }
              const control =
                property.value_type === "long_text" ? (
                  <textarea
                    id={controlId}
                    value={raw}
                    aria-label={ariaLabel}
                    disabled={disabled}
                    onChange={(event) =>
                      updateProperty(
                        recordIndex,
                        property.property_id,
                        event.target.value,
                        event.target.value === "",
                      )
                    }
                  />
                ) : (
                  <input
                    id={controlId}
                    type={
                      property.value_type === "url"
                        ? "url"
                        : property.value_type === "date"
                          ? "date"
                          : property.value_type === "integer" ||
                              property.value_type === "decimal"
                            ? "number"
                            : "text"
                    }
                    value={raw}
                    aria-label={ariaLabel}
                    disabled={disabled}
                    onChange={(event) =>
                      updateProperty(
                        recordIndex,
                        property.property_id,
                        parseAtomicValue(
                          event.target.value,
                          property.value_type,
                        ),
                        event.target.value === "",
                      )
                    }
                  />
                );
              return (
                <label
                  className="stage2-sheet-object-property"
                  htmlFor={controlId}
                  key={property.property_id}
                >
                  <span>{label}</span>
                  {control}
                </label>
              );
            })}
          </div>
        </section>
      ))}
      {field.field_contract.cardinality === "multiple" ? (
        <button
          type="button"
          className="stage2-sheet-add-record"
          disabled={
            disabled || records.length >= field.field_contract.maximum_values
          }
          onClick={() => updateRecords([...records, {}])}
          {...effectAttributes("press_feedback")}
        >
          <Plus aria-hidden="true" size={15} />
          添加记录
        </button>
      ) : null}
    </div>
  );
}

export function CellEditor({
  target,
  busy,
  readOnly = false,
  onClose,
  onSave,
}: Readonly<{
  target: SheetCellTarget;
  busy: boolean;
  readOnly?: boolean;
  onClose: () => void;
  onSave: (
    decision: ResourceStage2InformationReviewFieldDecision,
    sources: readonly ResourceManagerStage2ReviewSourceInput[],
  ) => Promise<boolean>;
}>) {
  const [decision, setDecision] = useState(() => ({ ...target.decision }));
  const [sources, setSources] = useState<
    ResourceManagerStage2ReviewSourceInput[]
  >(() => target.sources.map((source) => ({ ...source })));
  const [saving, setSaving] = useState(false);
  const editsDisabled = saving || busy || readOnly;
  const invalidSource = sources.some(
    (source) =>
      source.url.trim() !== source.url ||
      !isHttpUrl(source.url) ||
      (source.title !== null && source.title.trim() === ""),
  );
  const values = acceptedFieldValues(target.field, decision);
  const save = async () => {
    if (editsDisabled) return;
    setSaving(true);
    const saved = await onSave(
      { ...decision, replacement_source_refs: [] },
      decision.decision === "replace" ? sources : [],
    );
    setSaving(false);
    if (saved) onClose();
  };
  return (
    <div className="stage2-sheet-dialog-backdrop" role="presentation">
      <section
        className="stage2-sheet-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="stage2-sheet-dialog-title"
      >
        <header>
          <div>
            <p>
              {target.row.package_name} / {target.row.item_display_name}
            </p>
            <h3 id="stage2-sheet-dialog-title">
              {target.field.field_contract.display_name}
            </h3>
          </div>
          <button
            type="button"
            className="icon-button"
            onClick={onClose}
            disabled={saving || busy}
            aria-label="关闭"
            {...effectAttributes("press_feedback")}
          >
            <X aria-hidden="true" size={16} />
          </button>
        </header>

        <label className="stage2-sheet-control">
          <span>处理方式</span>
          <select
            value={decision.decision}
            disabled={editsDisabled}
            onChange={(event) => {
              const next = event.target
                .value as ResourceStage2InformationReviewFieldDecision["decision"];
              setDecision({
                ...decision,
                decision: next,
                replacement_values:
                  next === "replace" && decision.replacement_values.length === 0
                    ? [...values]
                    : decision.replacement_values,
                replacement_source_refs: [],
              });
            }}
          >
            <option value="accept_candidate">采用索引结果</option>
            <option value="replace">人工替换</option>
            <option value="accept_unknown">确认为未知</option>
            <option value="not_applicable">不适用</option>
          </select>
        </label>

        <div className="stage2-sheet-editor-section">
          <span className="stage2-sheet-editor-label">字段内容</span>
          {decision.decision === "replace" ? (
            target.field.field_contract.value_type === "json_object" &&
            target.field.field_contract.json_object_contract !== null ? (
              <StructuredJsonObjectEditor
                field={target.field}
                decision={decision}
                disabled={editsDisabled}
                onChange={setDecision}
              />
            ) : (
              <DraftValueEditor
                field={target.field.field_contract}
                decision={decision}
                disabled={editsDisabled}
                onChange={setDecision}
              />
            )
          ) : (
            <pre>{valueSummary(values)}</pre>
          )}
        </div>

        {decision.decision === "replace" ? (
          <div className="stage2-sheet-editor-section">
            <div className="stage2-sheet-editor-heading">
              <span className="stage2-sheet-editor-label">来源网址</span>
              <button
                type="button"
                className="icon-button"
                onClick={() =>
                  setSources([...sources, { url: "", title: null }])
                }
                disabled={editsDisabled || sources.length >= 64}
                aria-label="添加来源"
                {...effectAttributes("press_feedback")}
              >
                <Plus aria-hidden="true" size={16} />
              </button>
            </div>
            {sources.length === 0 ? (
              <p className="stage2-sheet-muted">没有来源</p>
            ) : null}
            {sources.map((source, index) => (
              <div className="stage2-sheet-source-editor" key={String(index)}>
                <input
                  type="url"
                  value={source.url}
                  placeholder="https://..."
                  aria-label={`来源网址 ${index + 1}`}
                  disabled={editsDisabled}
                  onChange={(event) =>
                    setSources(
                      sources.map((item, itemIndex) =>
                        itemIndex === index
                          ? { ...item, url: event.target.value }
                          : item,
                      ),
                    )
                  }
                />
                <input
                  type="text"
                  value={source.title ?? ""}
                  placeholder="来源标题"
                  aria-label={`来源标题 ${index + 1}`}
                  disabled={editsDisabled}
                  onChange={(event) =>
                    setSources(
                      sources.map((item, itemIndex) =>
                        itemIndex === index
                          ? { ...item, title: event.target.value || null }
                          : item,
                      ),
                    )
                  }
                />
                {source.url.startsWith("http") ? (
                  <a
                    href={source.url}
                    target="_blank"
                    rel="noreferrer"
                    className="icon-button"
                    aria-label="打开来源"
                  >
                    <ExternalLink aria-hidden="true" size={16} />
                  </a>
                ) : null}
                <button
                  type="button"
                  className="icon-button"
                  onClick={() =>
                    setSources(
                      sources.filter((_, itemIndex) => itemIndex !== index),
                    )
                  }
                  disabled={editsDisabled}
                  aria-label="删除来源"
                  {...effectAttributes("press_feedback")}
                >
                  <Trash2 aria-hidden="true" size={16} />
                </button>
              </div>
            ))}
            {invalidSource ? (
              <p className="stage2-sheet-inline-error">
                来源必须是完整的 HTTP 或 HTTPS 网址。
              </p>
            ) : null}
          </div>
        ) : null}

        <label className="stage2-sheet-control">
          <span>审核说明</span>
          <textarea
            value={decision.reason}
            disabled={editsDisabled}
            onChange={(event) =>
              setDecision({ ...decision, reason: event.target.value })
            }
          />
        </label>

        <footer>
          <button
            type="button"
            className="secondary-button"
            onClick={onClose}
            disabled={saving || busy}
            {...effectAttributes("press_feedback")}
          >
            {readOnly ? "关闭" : "取消"}
          </button>
          <button
            type="button"
            className="primary-button"
            onClick={() => void save()}
            disabled={editsDisabled || invalidSource}
            {...effectAttributes("press_feedback")}
          >
            <Check aria-hidden="true" size={16} />
            {saving ? "保存中" : "保存单元格"}
          </button>
        </footer>
      </section>
    </div>
  );
}

export function ResourceStage2ReviewSheetView({
  rows,
  truncated,
  loading,
  busy,
  readOnly = false,
  loadError,
  cellErrors,
  approvalErrors,
  onReload,
  onSaveCell,
  onApprove,
  onEditingChange,
}: SheetViewProps) {
  const [target, setTarget] = useState<SheetCellTarget | null>(null);
  const fields = useMemo(() => {
    const union = new Map<string, ResourceStage2InformationReviewField>();
    for (const row of rows) {
      for (const field of row.review?.pending.fields ?? []) {
        if (!union.has(field.field_id)) union.set(field.field_id, field);
      }
    }
    return [...union.values()];
  }, [rows]);
  const packageCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const row of rows)
      counts.set(row.entry_id, (counts.get(row.entry_id) ?? 0) + 1);
    return counts;
  }, [rows]);
  const page = useResourceTablePages(rows, { groupBy: (row) => row.entry_id });
  const rowHasRed = useMemo(
    () =>
      new Map(
        rows.map((row) => [
          row.session_id,
          resourceStage2SheetRowRedCellCount(row, cellErrors) > 0,
        ]),
      ),
    [cellErrors, rows],
  );
  const packageHasRed = useMemo(() => {
    const health = new Map<string, boolean>();
    for (const row of rows) {
      health.set(
        row.entry_id,
        (health.get(row.entry_id) ?? false) ||
          (rowHasRed.get(row.session_id) ?? false),
      );
    }
    return health;
  }, [rowHasRed, rows]);
  const redCellCount = resourceStage2SheetRedCellCount(
    rows,
    truncated,
    cellErrors,
  );
  const approvalEligible = !readOnly && redCellCount === 0;
  const openEditor = (
    row: ResourceManagerStage2ReviewSheetRow,
    field: ResourceStage2InformationReviewField,
    decision: ResourceStage2InformationReviewFieldDecision,
  ) => {
    setTarget({
      row,
      field,
      decision: { ...decision },
      sources: sourceInputsForCell(row, field, decision),
    });
    if (!readOnly) onEditingChange?.(true);
  };
  const closeEditor = () => {
    setTarget(null);
    onEditingChange?.(false);
  };

  return (
    <section className="stage2-sheet" aria-label="第二阶段：资源审核">
      <header className="stage2-sheet-toolbar">
        <div>
          <h2>第二阶段：资源审核</h2>
          <p>
            {rows.length} 个资源项，{redCellCount} 个红色单元格
          </p>
        </div>
        <div className="stage2-sheet-actions">
          <button
            type="button"
            className="icon-button"
            onClick={() => void onReload()}
            disabled={loading || busy}
            aria-label="刷新审查表"
            title="刷新审查表"
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw aria-hidden="true" size={17} />
          </button>
          <button
            type="button"
            className="primary-button"
            data-approval-eligible={approvalEligible ? "true" : "false"}
            onClick={readOnly ? undefined : () => void onApprove()}
            disabled={loading || busy || !approvalEligible || rows.length === 0}
            title={readOnly ? RESOURCE_INFORMATION_INDEX_DISABLED_REASON : undefined}
            {...effectAttributes("press_feedback")}
          >
            <Check aria-hidden="true" size={17} />
            {busy ? "正在批准" : "批准第二阶段表"}
          </button>
        </div>
      </header>

      {loadError !== "" ? (
        <div className="stage2-sheet-global-error">
          <AlertTriangle aria-hidden="true" size={17} />
          {loadError}
        </div>
      ) : null}
      {truncated ? (
        <div className="stage2-sheet-global-error">
          <AlertTriangle aria-hidden="true" size={17} />
          审查项超过单次安全上限，必须先缩小待审查范围。
        </div>
      ) : null}

      <ResourceTable
        label="第二阶段资源审核表格"
        viewportClassName="stage2-sheet-scroll"
        data-red-cell-count={redCellCount}
        loading={loading}
        scrollKey={page.pageKey}
        pager={<WorkListPager {...page.pager} label="第二阶段资源审核表分页" loading={loading} />}
        columns={[
          { id: "package", label: "资源包", className: "stage2-sheet-package-column", width: 150, min: 84 },
          { id: "item", label: "资源项", className: "stage2-sheet-item-column", width: 168, min: 98 },
          { id: "status", label: "状态", className: "stage2-sheet-status-column", width: 146, min: 84 },
          ...fields.map((field) => ({ id: `field-${field.field_id}`, label: field.field_contract.display_name, width: 156, min: 104 })),
        ]}
      >
          <tbody>
            {page.rows.map((row, rowIndex) => {
              const state = rowReviewState(row);
              const approvalError =
                approvalErrors[String(row.session_id)] ?? "";
              const blockingSystemMessages = rowSystemMessages(row, "");
              const systemMessages = rowSystemMessages(row, approvalError);
              const hasRed = rowHasRed.get(row.session_id) ?? true;
              const pendingFields = new Map(
                (state?.detail.payload.payload.pending.fields ?? []).map(
                  (field) => [field.field_id, field],
                ),
              );
              return (
                <tr key={row.session_id}>
                  {page.rows[rowIndex - 1]?.entry_id !== row.entry_id ? (
                    <th
                      className="stage2-sheet-package"
                      scope="rowgroup"
                      rowSpan={packageCounts.get(row.entry_id) ?? 1}
                      data-has-red={
                        packageHasRed.get(row.entry_id) ? "true" : "false"
                      }
                    >
                      {row.package_name}
                    </th>
                  ) : null}
                  <th
                    className="stage2-sheet-item"
                    scope="row"
                    data-has-red={hasRed ? "true" : "false"}
                  >
                    <strong>{row.item_display_name}</strong>
                    {row.item_containing_group !== null ? (
                      <span>{row.item_containing_group}</span>
                    ) : null}
                  </th>
                  <td
                    className="stage2-sheet-system-cell"
                    data-review-cell-tone={
                      blockingSystemMessages.length > 0
                        ? "blocked"
                        : approvalError !== ""
                          ? "uncertain"
                          : "trusted"
                    }
                  >
                    {systemMessages.length > 0 ? (
                      systemMessages.map((message) => (
                        <span key={message}>{message}</span>
                      ))
                    ) : (
                      <span>可审查</span>
                    )}
                  </td>
                  {fields.map((unionField) => {
                    const field = pendingFields.get(unionField.field_id);
                    if (field === undefined || state === null)
                      return (
                        <td
                          className="stage2-sheet-empty-cell"
                          data-review-cell-tone="optional"
                          key={unionField.field_id}
                        >
                          -
                        </td>
                      );
                    const result = fieldToneAndIssues(
                      row,
                      field,
                      state.draft,
                      state.detail,
                      cellErrors[cellKey(row.session_id, field.field_id)] ?? "",
                    );
                    const values = acceptedFieldValues(field, result.decision);
                    const sourceCount = sourceInputsForCell(
                      row,
                      field,
                      result.decision,
                    ).length;
                    const messages = result.issues
                      .filter((issue) => issue.fieldId === field.field_id)
                      .map((issue) => issue.message);
                    const editable = !busy && !readOnly && row.review?.state === "pending";
                    const canOpen = !busy && (readOnly || editable);
                    const toneLabel = {
                      blocked: "需要修正",
                      uncertain: "需要留意",
                      optional: "选填为空",
                      trusted: "内容有效",
                    }[result.tone];
                    return (
                      <td
                        className="stage2-sheet-field-cell"
                        data-review-cell-tone={result.tone}
                        key={field.field_id}
                      >
                        <button
                          type="button"
                          className="stage2-sheet-field-cell-content"
                          disabled={!canOpen}
                          aria-label={`${row.item_display_name} 的 ${field.field_contract.display_name}，${toneLabel}`}
                          title={
                            readOnly ? `${toneLabel}；双击查看历史详情` : editable
                              ? `${toneLabel}；双击编辑`
                              : `${toneLabel}；等待发布重试`
                          }
                          onDoubleClick={() =>
                            openEditor(row, field, result.decision)
                          }
                          onKeyDown={(event) => {
                            if (event.key === "Enter") {
                              event.preventDefault();
                              openEditor(row, field, result.decision);
                            }
                          }}
                          {...effectAttributes("press_feedback")}
                        >
                          <span className="stage2-sheet-value">
                            {valueSummary(values)}
                          </span>
                          <span className="stage2-sheet-cell-meta">
                            {sourceCount > 0 ? `来源 ${sourceCount}` : "无来源"}
                            {editable ? (
                              <Pencil aria-hidden="true" size={14} />
                            ) : null}
                          </span>
                          {messages.length > 0 ? (
                            <span className="stage2-sheet-cell-error">
                              {messages[0]}
                            </span>
                          ) : null}
                        </button>
                      </td>
                    );
                  })}
                </tr>
              );
            })}
            {!loading && rows.length === 0 ? (
              <tr>
                <td
                  className="stage2-sheet-empty"
                  colSpan={Math.max(3, fields.length + 3)}
                >
                  没有待审查的第二阶段索引。
                </td>
              </tr>
            ) : null}
          </tbody>
      </ResourceTable>

      {target !== null ? (
        <CellEditor
          key={cellKey(target.row.session_id, target.field.field_id)}
          target={target}
          busy={busy}
          readOnly={readOnly}
          onClose={closeEditor}
          onSave={(decision, sources) =>
            onSaveCell(target.row, decision, sources)
          }
        />
      ) : null}
    </section>
  );
}

function mergeSavedSources(
  row: ResourceManagerStage2ReviewSheetRow,
  decision: ResourceStage2InformationReviewFieldDecision,
  inputs: readonly ResourceManagerStage2ReviewSourceInput[],
  savedDecision: ResourceStage2InformationReviewFieldDecision | undefined,
): ResourceManagerStage2ReviewSheetSource[] {
  if (decision.decision !== "replace" || savedDecision === undefined)
    return row.sources;
  const refs = replacementSourceRefs(savedDecision);
  const retained = row.sources.filter(
    (source) =>
      source.field_id !== decision.field_id ||
      (row.review?.pending.fields
        .find((field) => field.field_id === decision.field_id)
        ?.candidate_source_refs?.includes(source.source_ref) ??
        false),
  );
  return [
    ...retained,
    ...refs.flatMap((sourceRef, index) => {
      const input = inputs[index];
      return input === undefined
        ? []
        : [
            {
              field_id: decision.field_id,
              source_ref: sourceRef,
              url: input.url,
              title: input.title,
              error: null,
            },
          ];
    }),
  ];
}

export function ResourceStage2ReviewSheetController({
  runtime,
  readOnly = false,
  onDirtyChange,
  onMutation,
}: ResourceStage2ReviewSheetControllerProps) {
  const [rows, setRows] = useState<ResourceManagerStage2ReviewSheetRow[]>([]);
  const [truncated, setTruncated] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState("");
  const [cellErrors, setCellErrors] = useState<Record<string, string>>({});
  const [approvalErrors, setApprovalErrors] = useState<Record<string, string>>(
    {},
  );

  const load = useCallback(async () => {
    setLoading(true);
    setLoadError("");
    try {
      const sheet = await runtime.loadStage2ReviewSheet();
      setRows(sheet.rows);
      setTruncated(sheet.truncated);
      setCellErrors({});
      setApprovalErrors({});
    } catch (error) {
      setLoadError(runtimeErrorText("载入第二阶段审查表", error));
    } finally {
      setLoading(false);
    }
  }, [runtime]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(
    () => () => {
      onDirtyChange?.(false);
    },
    [onDirtyChange],
  );

  const saveCell = useCallback(
    async (
      row: ResourceManagerStage2ReviewSheetRow,
      decision: ResourceStage2InformationReviewFieldDecision,
      sources: readonly ResourceManagerStage2ReviewSourceInput[],
    ) => {
      if (readOnly) return false;
      const key = cellKey(row.session_id, decision.field_id);
      try {
        const saved = await runtime.saveStage2ReviewCell({
          session_id: row.session_id,
          field_id: decision.field_id,
          decision,
          replacement_sources: [...sources],
        });
        setRows((current) =>
          current.map((currentRow) => {
            if (currentRow.session_id !== row.session_id) return currentRow;
            const savedDecision = saved.review.draft?.field_decisions.find(
              (item) => item.field_id === decision.field_id,
            );
            return {
              ...currentRow,
              review: saved.review,
              sources: mergeSavedSources(
                currentRow,
                decision,
                sources,
                savedDecision,
              ),
            };
          }),
        );
        setCellErrors((current) => {
          const next = { ...current };
          delete next[key];
          return next;
        });
        setApprovalErrors((current) => {
          const next = { ...current };
          delete next[String(row.session_id)];
          return next;
        });
        return true;
      } catch (error) {
        setCellErrors((current) => ({
          ...current,
          [key]: runtimeErrorText("保存单元格", error),
        }));
        return false;
      }
    },
    [readOnly, runtime],
  );

  const approve = useCallback(async () => {
    if (readOnly || resourceStage2SheetRedCellCount(rows, truncated, cellErrors) !== 0) {
      return;
    }
    setBusy(true);
    setLoadError("");
    try {
      const result = await runtime.approveStage2ReviewSheet();
      const failed = Object.fromEntries(
        result.rows.flatMap(
          (row: ResourceManagerStage2ReviewApprovalRowResult) =>
            row.status === "failed" && row.error_code !== null
              ? [[String(row.session_id), approvalErrorText(row.error_code)]]
              : [],
        ),
      );
      await onMutation?.();
      const sheet = await runtime.loadStage2ReviewSheet();
      setRows(sheet.rows);
      setTruncated(sheet.truncated);
      setApprovalErrors(failed);
      setCellErrors({});
    } catch (error) {
      setLoadError(runtimeErrorText("批准第二阶段审查表", error));
    } finally {
      setBusy(false);
    }
  }, [cellErrors, onMutation, readOnly, rows, runtime, truncated]);

  return (
    <ResourceStage2ReviewSheetView
      rows={rows}
      truncated={truncated}
      loading={loading}
      busy={busy}
      readOnly={readOnly}
      loadError={loadError}
      cellErrors={cellErrors}
      approvalErrors={approvalErrors}
      onReload={load}
      onSaveCell={saveCell}
      onApprove={approve}
      {...(onDirtyChange ? { onEditingChange: onDirtyChange } : {})}
    />
  );
}
