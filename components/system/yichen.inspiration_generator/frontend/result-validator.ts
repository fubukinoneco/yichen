import {
  compileTemplateCombination,
  renderCombinationBounded,
} from "./combination-parser.js";
import {
  type GeneratedRow,
  type RowEntry,
  recordValue,
  SESSION_CACHE_LIMIT_BYTES,
  sortFields,
  sortRowEntries,
  type TemplateDefinition,
  type ValidationIssue,
} from "./model.js";

export interface BatchValidationContext {
  raw: unknown;
  template: TemplateDefinition;
  generationSessionId: string;
  roundId: string;
  roundIndex: number;
  maxCombinedBytes?: number;
  candidateRevisions?: Readonly<Record<string, number>>;
}

export interface SingleRowValidationContext extends BatchValidationContext {
  rowEntryId: string;
  candidateRevision: number;
}

export type BatchValidationResult =
  | { ok: true; rows: GeneratedRow[] }
  | { ok: false; issues: ValidationIssue[] };

function issue(
  code: ValidationIssue["code"],
  message: string,
  extra: Partial<ValidationIssue> = {},
): ValidationIssue {
  return { code, message, ...extra };
}

function strictJson(raw: unknown): { value?: Record<string, unknown>; issues: ValidationIssue[] } {
  if (typeof raw !== "string") {
    return {
      issues: [issue("root_shape", "工作台终态结果必须是严格 JSON 文本。")],
    };
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {
        issues: [issue("root_shape", "响应根节点必须是 JSON 对象。")],
      };
    }
    return { value: parsed as Record<string, unknown>, issues: [] };
  } catch {
    return { issues: [issue("invalid_json", "响应不是严格 JSON。")] };
  }
}

function hasExactKeys(
  value: Record<string, unknown>,
  expected: string[],
): boolean {
  const keys = Object.keys(value).sort();
  const sortedExpected = [...expected].sort();
  return (
    keys.length === sortedExpected.length &&
    keys.every((key, index) => key === sortedExpected.at(index))
  );
}

function validateValues(
  value: unknown,
  template: TemplateDefinition,
  rowEntryId: string,
): { values?: Record<string, string>; issues: ValidationIssue[] } {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return {
      issues: [
        issue("row_shape", "values 必须是对象。", { row_entry_id: rowEntryId }),
      ],
    };
  }
  const record = value as Record<string, unknown>;
  const fields = sortFields(template.fields);
  const expected = fields.map((field) => field.field_id);
  if (!hasExactKeys(record, expected)) {
    const issues: ValidationIssue[] = [
      issue("field_set", `行 ${rowEntryId} 的字段集合不完整或含未知字段。`, {
        row_entry_id: rowEntryId,
      }),
    ];
    for (const field of fields) {
      if (!Object.hasOwn(record, field.field_id))
        issues.push(
          issue("missing_field", `缺少字段 ${field.field_id}。`, {
            row_entry_id: rowEntryId,
            field_id: field.field_id,
          }),
        );
    }
    for (const unknownKey of Object.keys(record).filter(
      (key) => !expected.includes(key),
    )) {
      issues.push(
        issue("unknown_field", `存在未知字段 ${unknownKey}。`, {
          row_entry_id: rowEntryId,
          field_id: unknownKey,
        }),
      );
    }
    return { issues };
  }
  const values = new Map<string, string>();
  const inputFields = new Map(Object.entries(record));
  const issues: ValidationIssue[] = [];
  for (const field of fields) {
    const rawField = inputFields.get(field.field_id);
    if (typeof rawField !== "string") {
      issues.push(
        issue("value_type", `字段“${field.label}”必须是字符串。`, {
          row_entry_id: rowEntryId,
          field_id: field.field_id,
        }),
      );
      continue;
    }
    // JSON.parse admits escaped lone surrogates that the native UTF-8 store cannot read.
    if (/[\uD800-\uDFFF]/u.test(rawField)) {
      issues.push(
        issue("value_type", `字段“${field.label}”含有不可保存的 Unicode 字符。`, {
          row_entry_id: rowEntryId,
          field_id: field.field_id,
        }),
      );
      continue;
    }
    values.set(field.field_id, rawField);
  }
  return issues.length
    ? { issues }
    : { values: Object.fromEntries(values), issues: [] };
}

function rowEntryMap(template: TemplateDefinition): Map<string, RowEntry> {
  return new Map(
    sortRowEntries(template.row_axis).map((entry) => [
      entry.row_entry_id,
      entry,
    ]),
  );
}

export function validateBatchResponse(
  context: BatchValidationContext,
): BatchValidationResult {
  const parsed = strictJson(context.raw);
  if (!parsed.value) return { ok: false, issues: parsed.issues };
  const root = parsed.value;
  const rootKeys = [
    "schema_version",
    "generation_session_id",
    "round_id",
    "round_index",
    "rows",
  ];
  if (!hasExactKeys(root, rootKeys))
    return {
      ok: false,
      issues: [issue("root_shape", "响应根字段不符合闭合 schema。 ")],
    };
  if (
    root.schema_version !== "1" ||
    root.generation_session_id !== context.generationSessionId ||
    root.round_id !== context.roundId ||
    root.round_index !== context.roundIndex
  ) {
    return {
      ok: false,
      issues: [
        issue(
          "identity_mismatch",
          "响应的 session、round 或 schema 身份不匹配。 ",
        ),
      ],
    };
  }
  if (!Array.isArray(root.rows))
    return { ok: false, issues: [issue("row_shape", "rows 必须是数组。 ")] };
  const entries = sortRowEntries(context.template.row_axis);
  if (root.rows.length !== entries.length)
    return {
      ok: false,
      issues: [issue("row_count", "rows 数量必须与模板行条目完全一致。 ")],
    };
  const expectedIds = new Set(entries.map((entry) => entry.row_entry_id));
  const seen = new Set<string>();
  const normalized = new Map<string, GeneratedRow>();
  const issues: ValidationIssue[] = [];
  const entryById = rowEntryMap(context.template);
  const compiled = compileTemplateCombination(context.template);
  if (!compiled.ok)
    return {
      ok: false,
      issues: [
        issue(
          "combination_invalid",
          compiled.errors[0]?.message ?? "组合规则无效。 ",
        ),
      ],
    };
  const combinedLimit = context.maxCombinedBytes ?? SESSION_CACHE_LIMIT_BYTES;
  let combinedBytes = 0;

  for (const item of root.rows) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      issues.push(issue("row_shape", "rows 中的每项必须是对象。"));
      continue;
    }
    const row = item as Record<string, unknown>;
    if (
      !hasExactKeys(row, ["row_entry_id", "values"]) ||
      typeof row.row_entry_id !== "string"
    ) {
      issues.push(issue("row_shape", "行必须只包含 row_entry_id 和 values。"));
      continue;
    }
    const rowId = row.row_entry_id;
    if (!expectedIds.has(rowId)) {
      issues.push(
        issue("unknown_row", `未知行条目 ${rowId}。`, { row_entry_id: rowId }),
      );
      continue;
    }
    if (seen.has(rowId)) {
      issues.push(
        issue("duplicate_row", `行条目 ${rowId} 重复。`, {
          row_entry_id: rowId,
        }),
      );
      continue;
    }
    seen.add(rowId);
    const checked = validateValues(row.values, context.template, rowId);
    issues.push(...checked.issues);
    if (!checked.values) continue;
    const entry = entryById.get(rowId);
    if (!entry) continue;
    const rendered = renderCombinationBounded(
      compiled.value,
      context.template,
      entry,
      checked.values,
      combinedLimit - combinedBytes,
    );
    if (!rendered.ok) {
      issues.push(
        issue("result_too_large", `行 ${rowId} 使本轮组合结果超过组件上限。`, {
          row_entry_id: rowId,
        }),
      );
      continue;
    }
    combinedBytes += rendered.bytes;
    normalized.set(rowId, {
      round_id: context.roundId,
      round_index: context.roundIndex,
      row_entry_id: rowId,
      candidate_revision: context.candidateRevisions
        ? (recordValue(context.candidateRevisions, rowId) ?? 1)
        : 1,
      values: checked.values,
      combined_text: rendered.text,
      status: "valid",
    });
  }
  for (const entry of entries) {
    if (!seen.has(entry.row_entry_id))
      issues.push(
        issue("missing_row", `缺少行条目 ${entry.row_entry_id}。`, {
          row_entry_id: entry.row_entry_id,
        }),
      );
  }
  if (issues.length) return { ok: false, issues };
  const rows = entries
    .map((entry) => normalized.get(entry.row_entry_id))
    .filter((row): row is GeneratedRow => Boolean(row));
  return { ok: true, rows };
}

export function validateSingleRowResponse(
  context: SingleRowValidationContext,
): BatchValidationResult {
  const parsed = strictJson(context.raw);
  if (!parsed.value) return { ok: false, issues: parsed.issues };
  const root = parsed.value;
  const rootKeys = [
    "schema_version",
    "generation_session_id",
    "round_id",
    "row_entry_id",
    "candidate_revision",
    "values",
  ];
  if (!hasExactKeys(root, rootKeys))
    return {
      ok: false,
      issues: [issue("root_shape", "单条响应根字段不符合闭合 schema。 ")],
    };
  if (
    root.schema_version !== "1" ||
    root.generation_session_id !== context.generationSessionId ||
    root.round_id !== context.roundId ||
    root.row_entry_id !== context.rowEntryId ||
    root.candidate_revision !== context.candidateRevision
  ) {
    return {
      ok: false,
      issues: [issue("identity_mismatch", "单条响应的身份或候选版本不匹配。 ")],
    };
  }
  const entry = rowEntryMap(context.template).get(context.rowEntryId);
  if (!entry)
    return {
      ok: false,
      issues: [
        issue("unknown_row", "目标行条目不存在。", {
          row_entry_id: context.rowEntryId,
        }),
      ],
    };
  const checked = validateValues(
    root.values,
    context.template,
    context.rowEntryId,
  );
  if (!checked.values) return { ok: false, issues: checked.issues };
  const compiled = compileTemplateCombination(context.template);
  if (!compiled.ok)
    return {
      ok: false,
      issues: [
        issue(
          "combination_invalid",
          compiled.errors[0]?.message ?? "组合规则无效。 ",
        ),
      ],
    };
  const rendered = renderCombinationBounded(
    compiled.value,
    context.template,
    entry,
    checked.values,
    context.maxCombinedBytes ?? SESSION_CACHE_LIMIT_BYTES,
  );
  if (!rendered.ok)
    return {
      ok: false,
      issues: [
        issue("result_too_large", "单条组合结果超过组件结果上限。", {
          row_entry_id: context.rowEntryId,
        }),
      ],
    };
  return {
    ok: true,
    rows: [
      {
        round_id: context.roundId,
        round_index: context.roundIndex,
        row_entry_id: context.rowEntryId,
        candidate_revision: context.candidateRevision,
        values: checked.values,
        combined_text: rendered.text,
        status: "valid",
      },
    ],
  };
}
