import {
  compileTemplateCombination,
  renderCombinationBounded,
} from "./combination-parser.js";
import {
  containsControlCharacter,
  type GeneratedRow,
  type RowEntry,
  recordValue,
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
  maxRawCharacters?: number;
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

function strictJson(
  raw: unknown,
  maxRawCharacters = 16_384,
): { value?: Record<string, unknown>; issues: ValidationIssue[] } {
  if (typeof raw === "string") {
    if (raw.length > maxRawCharacters) {
      return {
        issues: [issue("result_too_large", "工作台返回内容超过组件结果上限。")],
      };
    }
    const text = raw.trim();
    if (!text || text.startsWith("```") || text.endsWith("```")) {
      return {
        issues: [issue("invalid_json", "工作台返回了空内容或 Markdown 围栏。")],
      };
    }
    try {
      const parsed: unknown = JSON.parse(text);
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
  return {
    issues: [issue("root_shape", "工作台终态结果必须是严格 JSON 文本。")],
  };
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
  const recordMap = new Map(Object.entries(record));
  const fields = sortFields(template.fields);
  const expected = fields.map((field) => field.field_id);
  if (!hasExactKeys(record, expected)) {
    const issues: ValidationIssue[] = [
      issue("field_set", `行 ${rowEntryId} 的字段集合不完整或含未知字段。`, {
        row_entry_id: rowEntryId,
      }),
    ];
    for (const field of fields) {
      if (!(field.field_id in record))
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
  const issues: ValidationIssue[] = [];
  for (const field of fields) {
    const rawField = recordMap.get(field.field_id);
    if (typeof rawField !== "string") {
      issues.push(
        issue("value_type", `字段“${field.label}”必须是字符串。`, {
          row_entry_id: rowEntryId,
          field_id: field.field_id,
        }),
      );
      continue;
    }
    const trimmedField = rawField.trim();
    if (trimmedField === "暂无") {
      if (rawField !== "暂无") {
        issues.push(
          issue(
            "value_type",
            `字段“${field.label}”的缺失值必须精确写为“暂无”，不要添加空格。`,
            {
              row_entry_id: rowEntryId,
              field_id: field.field_id,
            },
          ),
        );
        continue;
      }
      if (field.required) {
        issues.push(
          issue(
            "required_empty",
            `必填字段“${field.label}”不能使用“暂无”，请填写实际内容。`,
            {
              row_entry_id: rowEntryId,
              field_id: field.field_id,
            },
          ),
        );
        continue;
      }
      values.set(field.field_id, "");
      continue;
    }
    if (trimmedField.toLowerCase() === "null") {
      issues.push(
        issue(
          "value_type",
          `字段“${field.label}”不能使用 null；可选字段缺失时写“暂无”。`,
          {
            row_entry_id: rowEntryId,
            field_id: field.field_id,
          },
        ),
      );
      continue;
    }
    if (!trimmedField) {
      issues.push(
        issue(
          "required_empty",
          field.required
            ? `必填字段“${field.label}”不能为空。`
            : `可选字段“${field.label}”没有内容时必须写“暂无”。`,
          {
            row_entry_id: rowEntryId,
            field_id: field.field_id,
          },
        ),
      );
      continue;
    }
    if (rawField.length > field.max_length) {
      issues.push(
        issue("value_too_long", `字段“${field.label}”超过长度上限。`, {
          row_entry_id: rowEntryId,
          field_id: field.field_id,
        }),
      );
    }
    if (containsControlCharacter(rawField)) {
      issues.push(
        issue("control_character", `字段“${field.label}”含有控制字符。`, {
          row_entry_id: rowEntryId,
          field_id: field.field_id,
        }),
      );
    }
    values.set(field.field_id, trimmedField);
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
  const parsed = strictJson(context.raw, context.maxRawCharacters);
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
  const combinedLimit = context.maxCombinedBytes ?? 1_048_576;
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
    const separatorBytes = normalized.size > 0 ? 1 : 0;
    const rendered = renderCombinationBounded(
      compiled.value,
      context.template,
      entry,
      checked.values,
      Math.max(0, combinedLimit - combinedBytes - separatorBytes),
    );
    if (!rendered.ok) {
      issues.push(
        issue("result_too_large", `行 ${rowId} 使本轮组合结果超过组件上限。`, {
          row_entry_id: rowId,
        }),
      );
      continue;
    }
    const combinedText = rendered.text;
    combinedBytes += rendered.bytes + separatorBytes;
    if (!combinedText)
      issues.push(
        issue("combination_invalid", `行 ${rowId} 组合后为空。`, {
          row_entry_id: rowId,
        }),
      );
    normalized.set(rowId, {
      round_id: context.roundId,
      round_index: context.roundIndex,
      row_entry_id: rowId,
      candidate_revision: context.candidateRevisions
        ? (recordValue(context.candidateRevisions, rowId) ?? 1)
        : 1,
      values: checked.values,
      combined_text: combinedText,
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
  const parsed = strictJson(context.raw, context.maxRawCharacters);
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
    context.maxCombinedBytes ?? 1_048_576,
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
  const combinedText = rendered.text;
  if (!combinedText)
    return {
      ok: false,
      issues: [
        issue("combination_invalid", "单条结果组合后为空。", {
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
        combined_text: combinedText,
        status: "valid",
      },
    ],
  };
}
