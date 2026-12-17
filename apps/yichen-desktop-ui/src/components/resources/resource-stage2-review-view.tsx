import {
  AlertTriangle,
  Check,
  FileClock,
  Pencil,
  Plus,
  Send,
  Trash2,
  X,
} from "lucide-react";
import { useState } from "react";

import type {
  ResourceIndexPipelineFieldContract,
  ResourceIndexPipelineFieldValueType,
  ResourceReviewDetail,
  ResourceReviewDetailPayload,
  ResourceReviewState,
  ResourceStage2InformationReviewDraft,
  ResourceStage2InformationReviewField,
  ResourceStage2InformationReviewFieldDecision,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import "./resource-stage2-review-view.css";
import { ResourceTable, resourceTableColumns } from "./resource-table.js";

export type ResourceStage2JsonValue =
  | null
  | boolean
  | number
  | string
  | readonly ResourceStage2JsonValue[]
  | { readonly [key: string]: ResourceStage2JsonValue };

export type ResourceStage2ReviewFieldContract =
  ResourceIndexPipelineFieldContract;

type Stage2ReviewPayload = Extract<
  ResourceReviewDetailPayload,
  { kind: "stage2_information" }
>;

export type ResourceStage2ReviewDetail = Omit<
  ResourceReviewDetail,
  "payload"
> & {
  payload: Stage2ReviewPayload;
};

export type ResourceStage2ReviewIssue = Readonly<{
  scope: "review" | "field" | "decision";
  code: string;
  message: string;
  fieldId?: string;
  control?: "decision" | "value" | "reason" | "evidence";
}>;

export type ResourceStage2ReviewViewProps = Readonly<{
  detail: ResourceReviewDetail;
  packageName?: string | null;
  itemDisplayName?: string | null;
  itemContainingGroup?: string | null;
  draft?: ResourceStage2InformationReviewDraft;
  draftDirty?: boolean;
  loadError?: string;
  editLockedReason?: string | null;
  loading?: boolean;
  busy?: boolean;
  onDraftChange?: (draft: ResourceStage2InformationReviewDraft) => void;
  onOpenSourceRef?: (
    fieldId: string,
    sourceRef: string,
  ) => void | Promise<void>;
  onReturn?: (reason: string) => void | Promise<void>;
  onReject?: (reason: string) => void | Promise<void>;
  onApprove?: (
    draft: ResourceStage2InformationReviewDraft,
  ) => void | Promise<void>;
}>;

const REVIEW_STATE_LABELS: Readonly<Record<ResourceReviewState, string>> = {
  pending: "待审核",
  publishing: "正在发布",
  published: "已发布",
  returned: "已退回",
  rejected: "已排除",
  stale: "来源已过期",
  integrity_blocked: "完整性阻断",
};

const valueText = (value: ResourceStage2JsonValue) =>
  typeof value === "string" ? value : JSON.stringify(value, null, 2);

export const resourceStage2ReviewValuesText = (
  values: readonly ResourceStage2JsonValue[],
) => values.map(valueText).join("\n");

const INTEGER_PATTERN = /^-?(?:0|[1-9]\d*)$/u;
const DECIMAL_PATTERN = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/u;
const CONTROL_CHARACTER_PATTERN = /\p{Cc}/u;
const MAX_TEXT_BYTES = 4_096;
const MAX_LONG_TEXT_BYTES = 65_536;
const MAX_JSON_BYTES = 65_536;
const MAX_DECIMAL_ABSOLUTE_VALUE = 1_000_000_000_000_000;

const utf8Length = (value: string) => new TextEncoder().encode(value).length;

export const resourceStage2ReviewValueFromText = (
  text: string,
  valueType: ResourceIndexPipelineFieldValueType,
): ResourceStage2JsonValue => {
  switch (valueType) {
    case "integer": {
      if (text !== text.trim() || !INTEGER_PATTERN.test(text)) return text;
      const value = Number(text);
      return Number.isSafeInteger(value) ? value : text;
    }
    case "decimal": {
      if (text !== text.trim() || !DECIMAL_PATTERN.test(text)) return text;
      const value = Number(text);
      return Number.isFinite(value) &&
        Math.abs(value) <= MAX_DECIMAL_ABSOLUTE_VALUE
        ? value
        : text;
    }
    case "boolean": {
      if (text === "true") return true;
      if (text === "false") return false;
      return text;
    }
    case "json_object": {
      try {
        return JSON.parse(text) as ResourceStage2JsonValue;
      } catch {
        return text;
      }
    }
    default:
      return text;
  }
};

function isStage2ReviewDetail(
  detail: ResourceReviewDetail,
): detail is ResourceStage2ReviewDetail {
  return detail.payload.kind === "stage2_information";
}

function jsonValues(values: readonly unknown[]): ResourceStage2JsonValue[] {
  return values as ResourceStage2JsonValue[];
}

type ResourceStage2DecisionWithReplacementEvidence =
  ResourceStage2InformationReviewFieldDecision & {
    replacement_source_refs?: string[];
  };

export function replacementSourceRefs(
  decision: ResourceStage2InformationReviewFieldDecision,
): string[] {
  const refs = (decision as ResourceStage2DecisionWithReplacementEvidence)
    .replacement_source_refs;
  return Array.isArray(refs)
    ? refs.filter((ref): ref is string => typeof ref === "string")
    : [];
}

function withReplacementSourceRefs(
  decision: ResourceStage2InformationReviewFieldDecision,
  refs: readonly string[] = replacementSourceRefs(decision),
): ResourceStage2InformationReviewFieldDecision {
  return {
    ...decision,
    replacement_source_refs: [...refs],
  } as ResourceStage2InformationReviewFieldDecision;
}

export function resourceStage2ReviewToggleReplacementSourceRef(
  decision: ResourceStage2InformationReviewFieldDecision,
  sourceRef: string,
  selected: boolean,
): ResourceStage2InformationReviewFieldDecision {
  const refs = new Set(replacementSourceRefs(decision));
  if (selected) refs.add(sourceRef);
  else refs.delete(sourceRef);
  return withReplacementSourceRefs(decision, [...refs].sort());
}

export function resourceStage2ReviewNormalizeDraft(
  draft: ResourceStage2InformationReviewDraft,
): ResourceStage2InformationReviewDraft {
  return {
    ...draft,
    field_decisions: draft.field_decisions.map((decision) =>
      withReplacementSourceRefs(decision),
    ),
  };
}

export function decisionForField(
  field: ResourceStage2InformationReviewField,
): ResourceStage2InformationReviewFieldDecision {
  const decision =
    field.candidate_status === "present"
      ? "accept_candidate"
      : field.candidate_status === "unknown"
        ? "accept_unknown"
        : field.candidate_status === "not_applicable"
          ? "not_applicable"
          : "replace";
  return withReplacementSourceRefs(
    {
      field_id: field.field_id,
      decision,
      replacement_values:
        decision === "replace" ? [...field.candidate_values] : [],
      reason: "",
    },
    [],
  );
}

export function resourceStage2ReviewWorkingDraft(
  detail: ResourceStage2ReviewDetail,
): ResourceStage2InformationReviewDraft {
  const { pending, draft } = detail.payload.payload;
  const savedByField = new Map(
    (draft?.field_decisions ?? []).map((decision) => [
      decision.field_id,
      decision,
    ]),
  );
  return resourceStage2ReviewNormalizeDraft({
    pending_id: pending.pending_id,
    expected_pending_revision: detail.header.pending_revision,
    draft_revision: detail.header.draft_revision + 1,
    classification_id: draft?.classification_id ?? pending.classification_id,
    classification_explanation:
      draft?.classification_explanation ?? pending.classification_explanation,
    field_decisions: pending.fields.map((field) => {
      const saved = savedByField.get(field.field_id);
      return saved === undefined
        ? decisionForField(field)
        : withReplacementSourceRefs(saved);
    }),
  });
}

const isJsonObject = (
  value: ResourceStage2JsonValue,
): value is { readonly [key: string]: ResourceStage2JsonValue } =>
  typeof value === "object" && value !== null && !Array.isArray(value);

function isIsoCalendarDate(value: string) {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/u.exec(value);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  if (year === 0 || month < 1 || month > 12) return false;
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const maximumDays = [
    31,
    leap ? 29 : 28,
    31,
    30,
    31,
    30,
    31,
    31,
    30,
    31,
    30,
    31,
  ];
  return day >= 1 && day <= (maximumDays[month - 1] ?? 0);
}

export function isHttpUrl(value: string) {
  if (value.trim() !== value || /\s/u.test(value)) return false;
  try {
    const url = new URL(value);
    return (
      (url.protocol === "http:" || url.protocol === "https:") &&
      url.hostname.length > 0 &&
      url.username === "" &&
      url.password === ""
    );
  } catch {
    return false;
  }
}

function jsonDepth(value: ResourceStage2JsonValue, depth = 0): number | null {
  if (depth > 12) return null;
  if (value === null || typeof value !== "object") return depth;
  const children = Array.isArray(value) ? value : Object.values(value);
  let maximum = depth;
  for (const child of children) {
    const childDepth = jsonDepth(child, depth + 1);
    if (childDepth === null) return null;
    maximum = Math.max(maximum, childDepth);
  }
  return maximum;
}

function validateAtomicValue(
  value: ResourceStage2JsonValue,
  valueType: ResourceIndexPipelineFieldValueType,
  path: string,
  errors: string[],
) {
  switch (valueType) {
    case "text":
    case "long_text": {
      const maximumBytes =
        valueType === "text" ? MAX_TEXT_BYTES : MAX_LONG_TEXT_BYTES;
      if (
        typeof value !== "string" ||
        value.trim() === "" ||
        CONTROL_CHARACTER_PATTERN.test(value) ||
        utf8Length(value) > maximumBytes
      ) {
        errors.push(`${path} 必须是非空且不含控制字符的文本。`);
      }
      return;
    }
    case "integer":
      if (typeof value !== "number" || !Number.isSafeInteger(value)) {
        errors.push(`${path} 必须是完整整数。`);
      }
      return;
    case "decimal":
      if (
        typeof value !== "number" ||
        !Number.isFinite(value) ||
        Math.abs(value) > MAX_DECIMAL_ABSOLUTE_VALUE
      ) {
        errors.push(`${path} 必须是有限小数。`);
      }
      return;
    case "boolean":
      if (typeof value !== "boolean")
        errors.push(`${path} 必须为 true 或 false。`);
      return;
    case "url":
      if (typeof value !== "string" || !isHttpUrl(value)) {
        errors.push(`${path} 必须是完整的 HTTP(S) URL。`);
      }
      return;
    case "date":
      if (typeof value !== "string" || !isIsoCalendarDate(value)) {
        errors.push(`${path} 必须是有效的 YYYY-MM-DD 日期。`);
      }
      return;
    case "json_object": {
      if (!isJsonObject(value) || jsonDepth(value) === null) {
        errors.push(`${path} 必须是深度受限的 JSON 对象。`);
        return;
      }
      const serialized = JSON.stringify(value);
      if (serialized === undefined || utf8Length(serialized) > MAX_JSON_BYTES) {
        errors.push(`${path} 超出 JSON 大小限制。`);
      }
    }
  }
}

function validateJsonObjectContract(
  field: ResourceIndexPipelineFieldContract,
  value: ResourceStage2JsonValue,
  path: string,
  errors: string[],
) {
  const contract = field.json_object_contract;
  if (!contract || !isJsonObject(value)) return;
  const definitions = new Map(
    contract.properties.map((property) => [property.property_id, property]),
  );
  if (!contract.allow_additional_properties) {
    for (const propertyId of Object.keys(value)) {
      if (!definitions.has(propertyId)) {
        errors.push(`${path} 含有未声明属性 ${propertyId}。`);
      }
    }
  }
  for (const property of contract.properties) {
    const propertyValue = value[property.property_id];
    const propertyPath = `${path}.${property.property_id}`;
    if (propertyValue === undefined) {
      if (property.minimum_values > 0)
        errors.push(`${propertyPath} 为必填属性。`);
      continue;
    }
    const values =
      property.cardinality === "multiple"
        ? Array.isArray(propertyValue)
          ? propertyValue
          : null
        : [propertyValue];
    if (values === null) {
      errors.push(`${propertyPath} 必须是数组。`);
      continue;
    }
    if (
      values.length < property.minimum_values ||
      values.length > property.maximum_values
    ) {
      errors.push(
        `${propertyPath} 的值数必须为 ${property.minimum_values} 到 ${property.maximum_values}。`,
      );
    }
    values.forEach((item, index) => {
      validateAtomicValue(
        item,
        property.value_type,
        property.cardinality === "multiple"
          ? `${propertyPath}[${index}]`
          : propertyPath,
        errors,
      );
    });
  }
}

export function validateResourceStage2ReviewIssues(
  detail: ResourceStage2ReviewDetail,
  draft: ResourceStage2InformationReviewDraft,
): ResourceStage2ReviewIssue[] {
  const { header } = detail;
  const { pending } = detail.payload.payload;
  const issues: ResourceStage2ReviewIssue[] = [];
  const reviewIssue = (code: string, message: string) =>
    issues.push({ scope: "review", code, message });
  const fieldIssue = (
    fieldId: string,
    code: string,
    message: string,
    control?: ResourceStage2ReviewIssue["control"],
    scope: ResourceStage2ReviewIssue["scope"] = "field",
  ) =>
    issues.push({
      scope,
      code,
      message,
      fieldId,
      ...(control === undefined ? {} : { control }),
    });
  if (header.state === "integrity_blocked") {
    reviewIssue(
      "review.integrity_blocked",
      "审核记录处于完整性阻断状态，禁止发布。",
    );
  }
  if (header.state !== "pending") {
    reviewIssue("review.state_not_pending", "只有待审核状态可以发布。");
  }
  if (pending.pending_id !== draft.pending_id) {
    reviewIssue(
      "review.pending_mismatch",
      "当前修改不属于这个资源项，请重新载入。",
    );
  }
  if (
    pending.pending_revision !== header.pending_revision ||
    draft.expected_pending_revision !== header.pending_revision
  ) {
    reviewIssue(
      "review.pending_revision_changed",
      "待审核修订已变化，请重新载入。",
    );
  }
  if (draft.draft_revision !== header.draft_revision + 1) {
    reviewIssue(
      "review.draft_revision_invalid",
      "当前修改版本无效，请重新载入。",
    );
  }
  const decisions = new Map(
    draft.field_decisions.map((decision) => [decision.field_id, decision]),
  );
  if (decisions.size !== draft.field_decisions.length) {
    reviewIssue("review.duplicate_decision", "审核草稿含有重复字段决定。");
  }
  const fields = new Map(
    pending.fields.map((field) => [field.field_id, field]),
  );
  for (const decision of draft.field_decisions) {
    if (!fields.has(decision.field_id)) {
      reviewIssue(
        "review.unknown_field",
        `审核草稿含有未知字段 ${decision.field_id}。`,
      );
    }
  }
  for (const field of pending.fields) {
    const contract = field.field_contract;
    const decision = decisions.get(field.field_id);
    if (!decision) {
      fieldIssue(
        field.field_id,
        "field.decision_missing",
        `${contract.display_name} 缺少人工决定。`,
        "decision",
      );
      continue;
    }
    const candidateMissing =
      decision.decision === "accept_candidate" &&
      field.candidate_status !== "present";
    if (candidateMissing) {
      fieldIssue(
        field.field_id,
        "decision.candidate_missing",
        `${contract.display_name} 没有可采用的候选值。`,
        "decision",
        "decision",
      );
    }
    const acceptedValues =
      decision.decision === "accept_candidate"
        ? jsonValues(field.candidate_values)
        : decision.decision === "replace"
          ? jsonValues(decision.replacement_values)
          : [];
    const unsubmitted =
      field.candidate_status === "missing" &&
      decision.decision === "replace" &&
      acceptedValues.length === 0;
    if (unsubmitted) {
      fieldIssue(
        field.field_id,
        "field.unsubmitted",
        `${contract.display_name}尚未提交结果。`,
        "value",
      );
    }
    if (
      acceptedValues.length < contract.minimum_values &&
      !candidateMissing &&
      !unsubmitted
    ) {
      fieldIssue(
        field.field_id,
        "field.minimum_values",
        `${contract.display_name} 至少需要 ${contract.minimum_values} 个值。`,
        "value",
      );
    }
    if (acceptedValues.length > contract.maximum_values) {
      fieldIssue(
        field.field_id,
        "field.maximum_values",
        `${contract.display_name} 最多允许 ${contract.maximum_values} 个值。`,
        "value",
      );
    }
    acceptedValues.forEach((value, index) => {
      const path =
        contract.cardinality === "multiple"
          ? `${contract.display_name}[${index}]`
          : contract.display_name;
      const valueErrors: string[] = [];
      validateAtomicValue(value, contract.value_type, path, valueErrors);
      if (contract.value_type === "json_object") {
        validateJsonObjectContract(contract, value, path, valueErrors);
      }
      valueErrors.forEach((message) => {
        fieldIssue(field.field_id, "field.value_invalid", message, "value");
      });
    });
    const acceptedSourceRefs =
      decision.decision === "replace"
        ? replacementSourceRefs(decision)
        : (field.candidate_source_refs ?? []);
    if (
      contract.evidence_requirement === "required" &&
      acceptedValues.length > 0 &&
      acceptedSourceRefs.length === 0
    ) {
      fieldIssue(
        field.field_id,
        "decision.evidence_required",
        `${contract.display_name} 缺少必需凭证。`,
        "evidence",
        "decision",
      );
    }
  }
  return issues;
}

export function validateResourceStage2ReviewDetail(
  detail: ResourceStage2ReviewDetail,
  draft: ResourceStage2InformationReviewDraft,
): string[] {
  return validateResourceStage2ReviewIssues(detail, draft).map(
    (issue) => issue.message,
  );
}

export type ResourceStage2ReviewCellTone =
  | "blocked"
  | "trusted"
  | "uncertain"
  | "optional";

export function acceptedFieldValues(
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
): ResourceStage2JsonValue[] {
  if (decision.decision === "accept_candidate") {
    return jsonValues(field.candidate_values);
  }
  if (decision.decision === "replace") {
    return jsonValues(decision.replacement_values);
  }
  return [];
}

function acceptedFieldSources(
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
): readonly string[] {
  return decision.decision === "replace"
    ? replacementSourceRefs(decision)
    : (field.candidate_source_refs ?? []);
}

export function resourceStage2ReviewCellTone(
  field: ResourceStage2InformationReviewField,
  decision: ResourceStage2InformationReviewFieldDecision,
  issues: readonly ResourceStage2ReviewIssue[] = [],
): ResourceStage2ReviewCellTone {
  if (issues.some((issue) => issue.fieldId === field.field_id)) {
    return "blocked";
  }
  const values = acceptedFieldValues(field, decision);
  if (values.length === 0) {
    if (field.field_id === "tags" || field.field_contract.minimum_values > 0) {
      return "blocked";
    }
    return decision.decision === "accept_unknown" ? "uncertain" : "optional";
  }
  if (
    field.field_contract.evidence_requirement === "required" &&
    acceptedFieldSources(field, decision).length === 0
  ) {
    return "blocked";
  }
  return "trusted";
}

export function resourceStage2ReviewRedCellCount(
  detail: ResourceStage2ReviewDetail,
  draft: ResourceStage2InformationReviewDraft,
  loadError = "",
): number {
  const issues = validateResourceStage2ReviewIssues(detail, draft);
  const fieldRedCount = resourceStage2ReviewFieldRedCellCount(
    detail,
    draft,
    issues,
  );
  return (
    fieldRedCount +
    (resourceStage2ReviewSystemMessages(detail, draft, loadError).length > 0
      ? 1
      : 0)
  );
}

export function resourceStage2ReviewSystemMessages(
  detail: ResourceStage2ReviewDetail,
  draft: ResourceStage2InformationReviewDraft,
  loadError = "",
): string[] {
  const messages = validateResourceStage2ReviewIssues(detail, draft)
    .filter(
      (issue) =>
        issue.scope === "review" &&
        (issue.code !== "review.state_not_pending" ||
          detail.header.state === "stale" ||
          detail.header.state === "integrity_blocked"),
    )
    .map((issue) => issue.message);
  if (loadError.trim() !== "") messages.unshift(loadError.trim());
  return [...new Set(messages)];
}

function resourceStage2ReviewFieldRedCellCount(
  detail: ResourceStage2ReviewDetail,
  draft: ResourceStage2InformationReviewDraft,
  issues: readonly ResourceStage2ReviewIssue[],
): number {
  const decisions = new Map(
    draft.field_decisions.map((decision) => [decision.field_id, decision]),
  );
  return detail.payload.payload.pending.fields.reduce((count, field) => {
    const decision = decisions.get(field.field_id) ?? decisionForField(field);
    return (
      count +
      (resourceStage2ReviewCellTone(field, decision, issues) === "blocked"
        ? 1
        : 0)
    );
  }, 0);
}

type DraftValueEditorProps = Readonly<{
  field: ResourceIndexPipelineFieldContract;
  decision: ResourceStage2InformationReviewFieldDecision;
  disabled: boolean;
  invalid?: boolean;
  describedBy?: string;
  onChange: (decision: ResourceStage2InformationReviewFieldDecision) => void;
}>;

export function DraftValueEditor({
  field,
  decision,
  disabled,
  invalid = false,
  describedBy,
  onChange,
}: DraftValueEditorProps) {
  if (
    decision.decision === "accept_unknown" ||
    decision.decision === "not_applicable"
  ) {
    return (
      <div
        className="stage2-review-special-value"
        data-invalid={invalid ? "true" : undefined}
        aria-describedby={invalid ? describedBy : undefined}
      >
        {decision.decision === "accept_unknown"
          ? "本字段接受未知值"
          : "本字段不适用"}
      </div>
    );
  }

  const values = jsonValues(decision.replacement_values);
  const updateValues = (next: readonly ResourceStage2JsonValue[]) =>
    onChange(
      withReplacementSourceRefs(
        {
          ...decision,
          decision: "replace",
          replacement_values: [...next],
        },
        [],
      ),
    );
  const updateItem = (index: number, value: ResourceStage2JsonValue) =>
    updateValues(
      values.map((item, itemIndex) => (itemIndex === index ? value : item)),
    );
  const removeItem = (index: number) =>
    updateValues(values.filter((_, itemIndex) => itemIndex !== index));
  const addItem = () =>
    updateValues([
      ...values,
      field.value_type === "boolean"
        ? false
        : field.value_type === "json_object"
          ? {}
          : "",
    ]);

  function renderValueInput(
    value: ResourceStage2JsonValue | undefined,
    index: number,
  ) {
    const ariaLabel =
      field.cardinality === "multiple"
        ? `${field.display_name}第 ${index + 1} 个值`
        : `${field.display_name}字段值`;
    const updateText = (nextText: string) => {
      if (field.cardinality === "single" && nextText === "") {
        updateValues([]);
        return;
      }
      const nextValue = resourceStage2ReviewValueFromText(
        nextText,
        field.value_type,
      );
      if (field.cardinality === "single") updateValues([nextValue]);
      else updateItem(index, nextValue);
    };
    if (field.value_type === "boolean") {
      return (
        <select
          className="stage2-review-value-select"
          value={value === true ? "true" : value === false ? "false" : ""}
          disabled={disabled}
          aria-label={ariaLabel}
          aria-invalid={invalid || undefined}
          aria-describedby={invalid ? describedBy : undefined}
          onChange={(event) => updateText(event.target.value)}
        >
          <option value="">未填写</option>
          <option value="true">true</option>
          <option value="false">false</option>
        </select>
      );
    }
    const text =
      value === undefined
        ? ""
        : typeof value === "string"
          ? value
          : JSON.stringify(value);
    if (
      field.value_type === "long_text" ||
      field.value_type === "json_object"
    ) {
      return (
        <textarea
          className="stage2-review-value-textarea"
          value={text}
          disabled={disabled}
          aria-label={ariaLabel}
          aria-invalid={invalid || undefined}
          aria-describedby={invalid ? describedBy : undefined}
          onChange={(event) => updateText(event.target.value)}
        />
      );
    }
    return (
      <input
        className="stage2-review-value-input"
        type={
          field.value_type === "date"
            ? "date"
            : field.value_type === "url"
              ? "url"
              : "text"
        }
        inputMode={
          field.value_type === "integer"
            ? "numeric"
            : field.value_type === "decimal"
              ? "decimal"
              : undefined
        }
        value={text}
        disabled={disabled}
        aria-label={ariaLabel}
        aria-invalid={invalid || undefined}
        aria-describedby={invalid ? describedBy : undefined}
        onChange={(event) => updateText(event.target.value)}
      />
    );
  }

  if (field.cardinality === "single") {
    return renderValueInput(values[0], 0);
  }
  return (
    <div
      className="stage2-review-value-list"
      data-invalid={invalid ? "true" : undefined}
      aria-describedby={invalid ? describedBy : undefined}
    >
      {values.map((value, index) => (
        <div
          className="stage2-review-value-item"
          data-value-index={index}
          // The ordered contract values do not carry stable per-value IDs.
          // biome-ignore lint/suspicious/noArrayIndexKey: preserving editor state is safer than deriving keys from mutable values.
          key={`${field.field_id}:${index}`}
        >
          {renderValueInput(value, index)}
          <button
            type="button"
            className="stage2-review-remove-value"
            title="删除这个值"
            aria-label={`删除${field.display_name}第 ${index + 1} 个值`}
            disabled={disabled}
            onClick={() => removeItem(index)}
            {...effectAttributes("press_feedback")}
          >
            <Trash2 size={15} aria-hidden="true" />
          </button>
        </div>
      ))}
      <button
        type="button"
        className="stage2-review-quiet-button stage2-review-add-value"
        disabled={disabled || values.length >= field.maximum_values}
        onClick={addItem}
        {...effectAttributes("press_feedback")}
      >
        <Plus size={15} aria-hidden="true" />
        添加一个值
      </button>
    </div>
  );
}

export function ResourceStage2ReviewView({
  detail,
  packageName = null,
  itemDisplayName = null,
  itemContainingGroup = null,
  draft: suppliedDraft,
  draftDirty,
  loadError,
  editLockedReason = null,
  loading = false,
  busy = false,
  onDraftChange,
  onOpenSourceRef,
  onReturn,
  onReject,
  onApprove,
}: ResourceStage2ReviewViewProps) {
  const [editingFieldId, setEditingFieldId] = useState<string | null>(null);
  const [unitReason, setUnitReason] = useState("");
  if (!isStage2ReviewDetail(detail)) {
    return (
      <section className="stage2-review-view" aria-label="第二阶段审核详情">
        <div className="stage2-review-blocking-error" role="alert">
          <AlertTriangle size={18} aria-hidden="true" />
          <div>
            <strong>审核载荷类型不匹配</strong>
            <p>当前详情不是第二阶段信息索引审核记录。</p>
          </div>
        </div>
      </section>
    );
  }

  const { header } = detail;
  const { pending, draft: savedDraft } = detail.payload.payload;
  const packageDisplayName =
    packageName?.trim() || `资源包 #${header.resource_id}`;
  const itemDisplay =
    itemDisplayName?.trim() || header.item_id || "资源项标识缺失";
  const draft = suppliedDraft ?? resourceStage2ReviewWorkingDraft(detail);
  const dirty = draftDirty ?? savedDraft === null;
  const decisions = new Map(
    draft.field_decisions.map((decision) => [decision.field_id, decision]),
  );
  const validationIssues = validateResourceStage2ReviewIssues(detail, draft);
  const systemMessages = resourceStage2ReviewSystemMessages(
    detail,
    draft,
    loadError,
  );
  const redCellCount = resourceStage2ReviewRedCellCount(
    detail,
    draft,
    loadError,
  );
  const frozen =
    busy ||
    loading ||
    Boolean(loadError) ||
    Boolean(editLockedReason) ||
    header.state !== "pending";

  function updateDecision(next: ResourceStage2InformationReviewFieldDecision) {
    onDraftChange?.({
      ...draft,
      field_decisions: pending.fields.map(
        (field) =>
          (field.field_id === next.field_id
            ? next
            : decisions.get(field.field_id)) ?? decisionForField(field),
      ),
    });
  }

  return (
    <section
      className="stage2-review-view"
      aria-label="第二阶段审核详情"
      data-review-health={redCellCount > 0 ? "needs-input" : "ready"}
      data-red-cell-count={redCellCount}
    >
      <header className="stage2-review-header">
        <div>
          <h2>信息索引审核</h2>
          <p>{pending.classification_explanation}</p>
        </div>
        <div className="stage2-review-header-state">
          <span
            className={`stage2-review-status stage2-review-status-${header.state}`}
          >
            {REVIEW_STATE_LABELS[header.state]}
          </span>
        </div>
      </header>

      {header.anomaly_flags.length > 0 ? (
        <div className="stage2-review-anomalies" role="status">
          <AlertTriangle size={17} aria-hidden="true" />
          <div>
            <strong>检测到审核异常</strong>
            <span>{header.anomaly_flags.join(" · ")}</span>
          </div>
        </div>
      ) : null}

      {loadError ? (
        <div className="stage2-review-blocking-error" role="alert">
          <AlertTriangle size={18} aria-hidden="true" />
          <div>
            <strong>待审核数据未完整载入</strong>
            <p>{loadError}</p>
          </div>
        </div>
      ) : null}

      {editLockedReason ? (
        <div className="stage2-review-blocking-error" role="status">
          <AlertTriangle size={18} aria-hidden="true" />
          <div>
            <strong>审核操作已锁定</strong>
            <p>{editLockedReason}</p>
          </div>
        </div>
      ) : null}

      {dirty ? (
        <div className="stage2-review-draft-notice" role="status">
          正在保存单格修改...
        </div>
      ) : null}

      {loading ? (
        <div className="stage2-review-loading" role="status">
          正在读取待审核数据...
        </div>
      ) : (
        <ResourceTable
          label="第二阶段审核详情表格"
          viewportClassName="stage2-review-sheet-wrap"
          className="stage2-review-sheet"
          columns={[
            ...resourceTableColumns([["资源包", 144, 88], ["资源项", 162, 96], ["系统状态", 145, 86]]),
            ...pending.fields.map((field) => ({
              id: `field-${field.field_id}`, label: field.field_contract.display_name,
              title: field.field_contract.explanation, width: 152, min: 108,
              ...(field.field_id === "tags" ? { heading: <>{field.field_contract.display_name}<strong>必填</strong></> } : {}),
            })),
          ]}
        >
            <tbody>
              <tr>
                <th scope="row" className="stage2-review-package-cell">
                  {packageDisplayName}
                </th>
                <th scope="row" className="stage2-review-item-cell">
                  <strong>{itemDisplay}</strong>
                  {itemContainingGroup?.trim() ? (
                    <span>{itemContainingGroup.trim()}</span>
                  ) : null}
                </th>
                <td
                  data-field-id="__system__"
                  data-review-cell-tone={
                    systemMessages.length > 0 ? "blocked" : "trusted"
                  }
                >
                  <span className="stage2-review-cell-state">
                    {systemMessages.length > 0 ? "待处理" : "正常"}
                  </span>
                  <pre>
                    {systemMessages.length > 0
                      ? systemMessages.join("\n")
                      : REVIEW_STATE_LABELS[header.state]}
                  </pre>
                </td>
                {pending.fields.map((field) => {
                  const decision =
                    decisions.get(field.field_id) ?? decisionForField(field);
                  const values = acceptedFieldValues(field, decision);
                  const sources = acceptedFieldSources(field, decision);
                  const tone = resourceStage2ReviewCellTone(
                    field,
                    decision,
                    validationIssues,
                  );
                  return (
                    <td
                      key={field.field_id}
                      data-field-id={field.field_id}
                      data-review-cell-tone={tone}
                      tabIndex={frozen ? -1 : 0}
                      onDoubleClick={() =>
                        !frozen && setEditingFieldId(field.field_id)
                      }
                      onKeyDown={(event) => {
                        if (
                          !frozen &&
                          (event.key === "Enter" || event.key === " ")
                        ) {
                          event.preventDefault();
                          setEditingFieldId(field.field_id);
                        }
                      }}
                    >
                      <button
                        type="button"
                        className="stage2-review-cell-edit"
                        aria-label={`编辑${field.field_contract.display_name}`}
                        title={`编辑${field.field_contract.display_name}`}
                        disabled={frozen}
                        onClick={() => setEditingFieldId(field.field_id)}
                        {...effectAttributes("press_feedback")}
                      >
                        <Pencil size={14} aria-hidden="true" />
                      </button>
                      <span className="stage2-review-cell-state">
                        {tone === "blocked"
                          ? "待处理"
                          : tone === "trusted"
                            ? "确定"
                            : tone === "uncertain"
                              ? "不确定"
                              : "暂无"}
                      </span>
                      <pre>
                        {values.length > 0
                          ? resourceStage2ReviewValuesText(values)
                          : "空"}
                      </pre>
                      {sources.length > 0 ? (
                        <span
                          className="stage2-review-cell-source"
                          title={sources.join("\n")}
                        >
                          来源 {sources.length}
                        </span>
                      ) : null}
                    </td>
                  );
                })}
              </tr>
            </tbody>
        </ResourceTable>
      )}

      {editingFieldId === null
        ? null
        : pending.fields
            .filter((field) => field.field_id === editingFieldId)
            .map((field) => {
              const decision =
                decisions.get(field.field_id) ?? decisionForField(field);
              const fieldIssues = validationIssues.filter(
                (issue) => issue.fieldId === field.field_id,
              );
              const issueId = `stage2-review-field-${field.field_id}-issues`;
              return (
                <section
                  key={field.field_id}
                  className="stage2-review-cell-dialog"
                  role="dialog"
                  aria-modal="true"
                  aria-labelledby={`stage2-review-field-${field.field_id}-title`}
                >
                  <header>
                    <div>
                      <h3 id={`stage2-review-field-${field.field_id}-title`}>
                        {field.field_contract.display_name}
                      </h3>
                      <p>{field.field_contract.explanation}</p>
                    </div>
                    <button
                      type="button"
                      aria-label="关闭字段编辑"
                      title="关闭"
                      onClick={() => setEditingFieldId(null)}
                      {...effectAttributes("press_feedback")}
                    >
                      <X size={17} aria-hidden="true" />
                    </button>
                  </header>
                  <div className="stage2-review-cell-modes">
                    <button
                      type="button"
                      className={
                        decision.decision === "accept_candidate"
                          ? "is-active"
                          : ""
                      }
                      disabled={frozen || field.candidate_status !== "present"}
                      onClick={() =>
                        updateDecision(
                          withReplacementSourceRefs(
                            {
                              ...decision,
                              decision: "accept_candidate",
                              replacement_values: [],
                              reason: "",
                            },
                            [],
                          ),
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <Check size={14} aria-hidden="true" />
                      采用结果
                    </button>
                    <button
                      type="button"
                      className={
                        decision.decision === "replace" ? "is-active" : ""
                      }
                      disabled={frozen}
                      onClick={() =>
                        updateDecision(
                          withReplacementSourceRefs(
                            {
                              ...decision,
                              decision: "replace",
                              replacement_values:
                                decision.replacement_values.length > 0
                                  ? decision.replacement_values
                                  : field.candidate_values,
                              reason: "",
                            },
                            replacementSourceRefs(decision),
                          ),
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      人工填写
                    </button>
                    <button
                      type="button"
                      className={
                        decision.decision === "not_applicable"
                          ? "is-active"
                          : ""
                      }
                      disabled={frozen || field.field_id === "tags"}
                      onClick={() =>
                        updateDecision(
                          withReplacementSourceRefs(
                            {
                              ...decision,
                              decision: "not_applicable",
                              replacement_values: [],
                              reason: "",
                            },
                            [],
                          ),
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      暂无
                    </button>
                    <button
                      type="button"
                      className={
                        decision.decision === "accept_unknown"
                          ? "is-active"
                          : ""
                      }
                      disabled={frozen || field.field_id === "tags"}
                      onClick={() =>
                        updateDecision(
                          withReplacementSourceRefs(
                            {
                              ...decision,
                              decision: "accept_unknown",
                              replacement_values: [],
                              reason: "",
                            },
                            [],
                          ),
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      不确定
                    </button>
                  </div>
                  <DraftValueEditor
                    field={field.field_contract}
                    decision={decision}
                    disabled={frozen || decision.decision !== "replace"}
                    invalid={fieldIssues.some(
                      (issue) => issue.control === "value",
                    )}
                    describedBy={issueId}
                    onChange={updateDecision}
                  />
                  {(field.candidate_source_refs ?? []).length > 0 ? (
                    <ul className="stage2-review-source-refs">
                      {(field.candidate_source_refs ?? []).map((sourceRef) => (
                        <li key={sourceRef}>
                          <label>
                            <input
                              type="checkbox"
                              checked={replacementSourceRefs(decision).includes(
                                sourceRef,
                              )}
                              disabled={
                                frozen || decision.decision !== "replace"
                              }
                              onChange={(event) =>
                                updateDecision(
                                  resourceStage2ReviewToggleReplacementSourceRef(
                                    decision,
                                    sourceRef,
                                    event.target.checked,
                                  ),
                                )
                              }
                            />
                            <span>{sourceRef}</span>
                          </label>
                          {onOpenSourceRef ? (
                            <button
                              type="button"
                              onClick={() =>
                                void onOpenSourceRef(field.field_id, sourceRef)
                              }
                              {...effectAttributes("press_feedback")}
                            >
                              查看来源
                            </button>
                          ) : null}
                        </li>
                      ))}
                    </ul>
                  ) : null}
                  {fieldIssues.length > 0 ? (
                    <ul id={issueId} className="stage2-review-field-errors">
                      {fieldIssues.map((issue) => (
                        <li key={`${issue.code}:${issue.message}`}>
                          {issue.message}
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </section>
              );
            })}

      <footer className="stage2-review-footer">
        <div className="stage2-review-secondary-actions">
          <input
            value={unitReason}
            disabled={frozen}
            aria-label="否决或退回原因"
            placeholder="否决或退回原因"
            onChange={(event) => setUnitReason(event.target.value)}
          />
          <button
            type="button"
            disabled={frozen || !onReturn || unitReason.trim() === ""}
            onClick={() => void onReturn?.(unitReason.trim())}
            {...effectAttributes("press_feedback")}
          >
            <FileClock size={16} aria-hidden="true" />
            退回
          </button>
          <button
            type="button"
            disabled={frozen || !onReject || unitReason.trim() === ""}
            onClick={() => void onReject?.(unitReason.trim())}
            {...effectAttributes("press_feedback")}
          >
            <X size={16} aria-hidden="true" />
            否决
          </button>
        </div>
        <div className="stage2-review-primary-actions">
          <button
            type="button"
            className="stage2-review-publish"
            data-approval-eligible={redCellCount === 0 ? "true" : "false"}
            disabled={frozen || !onApprove || redCellCount > 0}
            onClick={() => void onApprove?.(draft)}
            {...effectAttributes("press_feedback")}
          >
            <Send size={16} aria-hidden="true" />
            批准
          </button>
        </div>
      </footer>
    </section>
  );
}
