import type {
  ComponentWorkbenchAssetBinding,
  ComponentWorkbenchJsonObject,
  ComponentWorkbenchJsonValue,
  ComponentWorkbenchTaskSubmitRequest,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import {
  type RichDocument,
  type RowEntry,
  richDocumentToPlainText,
  sortFields,
  sortRowEntries,
  type TemplateDefinition,
} from "./model.js";
import { TEMPLATE_LIMITS } from "./template-model.js";

export type WorkbenchContentPart =
  | { type: "text"; text: string }
  | { type: "asset_ref"; asset_id: string };

export interface BatchPromptRequest {
  goal: string;
  acceptance_contract: ComponentWorkbenchTaskSubmitRequest["acceptance_contract"];
  context: ComponentWorkbenchJsonObject;
  asset_bindings: ComponentWorkbenchAssetBinding[];
  business_input: ComponentWorkbenchJsonObject;
  round_id: string;
  generation_session_id: string;
}

export interface SingleRowPromptRequest extends BatchPromptRequest {
  row_entry_id: string;
  candidate_revision: number;
}

const SYSTEM_INSTRUCTION = [
  "按 context.task_input 自主完成本次灵感生成。字段的 required 和 max_length 是填写偏好；没有合适内容的单元格可以填空字符串。",
  "按工作台终态协议，把符合 context.task_input.response_schema 的完整业务 JSON 序列化到 proposal.summary，供工作台作为 result_summary 交付，不加 Markdown 围栏。",
  `终报最多 ${TEMPLATE_LIMITS.workbenchResultCharacters} 个 Unicode 字符。提交前自行简单核对 JSON 可解析、目标身份及行列与输入相符。`,
].join("\n");

export function richDocumentToWorkbenchParts(richDocument: RichDocument): {
  parts: WorkbenchContentPart[];
  hasImages: boolean;
  assetBindings: ComponentWorkbenchAssetBinding[];
} {
  const parts: WorkbenchContentPart[] = [];
  const assetBindings: ComponentWorkbenchAssetBinding[] = [];
  for (const part of richDocument.parts) {
    if (part.kind === "text" && part.text)
      parts.push({ type: "text", text: part.text });
    if (part.kind === "image" && "binding" in part) {
      assetBindings.push(part.binding);
      parts.push({ type: "asset_ref", asset_id: part.asset_ref });
    }
  }
  return { parts, hasImages: assetBindings.length > 0, assetBindings };
}

function uniqueAssetBindings(
  bindings: readonly ComponentWorkbenchAssetBinding[],
): ComponentWorkbenchAssetBinding[] {
  return [
    ...new Map(bindings.map((binding) => [binding.asset_id, binding])).values(),
  ];
}

function fieldData(
  template: TemplateDefinition,
): ComponentWorkbenchJsonValue[] {
  return sortFields(template.fields).map((field) => ({
    field_id: field.field_id,
    label: field.label,
    explanation: richDocumentToPlainText(field.explanation),
    required: field.required,
    max_length: field.max_length,
  }));
}

function rowData(rows: RowEntry[]): ComponentWorkbenchJsonValue[] {
  return rows.map((entry) => ({
    row_entry_id: entry.row_entry_id,
    label: entry.label,
    description: entry.description,
  }));
}

function createValuesSchema(
  template: TemplateDefinition,
): ComponentWorkbenchJsonObject {
  const fields = sortFields(template.fields);
  const properties = Object.fromEntries(
    fields.map((field) => [field.field_id, { type: "string" }]),
  );
  const required = fields.map((field) => field.field_id);
  return {
    type: "object",
    additionalProperties: false,
    properties,
    required,
  };
}

export function buildBatchResponseSchema(
  template: TemplateDefinition,
  sessionId: string,
  roundId: string,
  roundIndex: number,
): ComponentWorkbenchJsonObject {
  const rows = sortRowEntries(template.row_axis);
  return {
    type: "object",
    additionalProperties: false,
    properties: {
      schema_version: { type: "string", enum: ["1"] },
      generation_session_id: { type: "string", enum: [sessionId] },
      round_id: { type: "string", enum: [roundId] },
      round_index: { type: "integer", enum: [roundIndex] },
      rows: {
        type: "array",
        minItems: rows.length,
        maxItems: rows.length,
        items: {
          type: "object",
          additionalProperties: false,
          properties: {
            row_entry_id: {
              type: "string",
              enum: rows.map((row) => row.row_entry_id),
            },
            values: createValuesSchema(template),
          },
          required: ["row_entry_id", "values"],
        },
      },
    },
    required: [
      "schema_version",
      "generation_session_id",
      "round_id",
      "round_index",
      "rows",
    ],
  };
}

export function buildSingleRowResponseSchema(
  template: TemplateDefinition,
  sessionId: string,
  roundId: string,
  rowEntryId: string,
  candidateRevision: number,
): ComponentWorkbenchJsonObject {
  return {
    type: "object",
    additionalProperties: false,
    properties: {
      schema_version: { type: "string", enum: ["1"] },
      generation_session_id: { type: "string", enum: [sessionId] },
      round_id: { type: "string", enum: [roundId] },
      row_entry_id: { type: "string", enum: [rowEntryId] },
      candidate_revision: { type: "integer", enum: [candidateRevision] },
      values: createValuesSchema(template),
    },
    required: [
      "schema_version",
      "generation_session_id",
      "round_id",
      "row_entry_id",
      "candidate_revision",
      "values",
    ],
  };
}

function buildRequestParts(
  template: TemplateDefinition,
  rows: RowEntry[],
  extraPrompt: RichDocument,
  roundId: string,
  sessionId: string,
  roundIndex: number,
  responseSchema: ComponentWorkbenchJsonObject,
): {
  parts: WorkbenchContentPart[];
  taskInput: ComponentWorkbenchJsonObject;
  hasImages: boolean;
  assetBindings: ComponentWorkbenchAssetBinding[];
} {
  const extra = richDocumentToWorkbenchParts(extraPrompt);
  const assetBindings = [...extra.assetBindings];
  const data = {
    template_name: template.name,
    template_revision: template.template_revision,
    task_instruction: template.task_instruction,
    row_axis: {
      axis_id: template.row_axis.axis_id,
      label: template.row_axis.label,
      entries: rowData(rows),
    },
    fields: fieldData(template),
    combination_pattern: template.combination_pattern,
    generation_session_id: sessionId,
    round_id: roundId,
    round_index: roundIndex,
    response_schema: responseSchema,
  };
  const parts: WorkbenchContentPart[] = [...extra.parts];
  for (const field of sortFields(template.fields)) {
    const explanation = richDocumentToWorkbenchParts(field.explanation);
    const images = explanation.parts.filter(
      (part) => part.type === "asset_ref",
    );
    if (images.length) {
      parts.push({ type: "text", text: `字段 ${field.field_id} 的补充图片：` });
      parts.push(...images);
      assetBindings.push(...explanation.assetBindings);
    }
  }
  return {
    parts,
    taskInput: data,
    hasImages:
      extra.hasImages || parts.some((part) => part.type === "asset_ref"),
    assetBindings: uniqueAssetBindings(assetBindings),
  };
}

export function buildBatchPrompt(input: {
  template: TemplateDefinition;
  rows: RowEntry[];
  extraPrompt: RichDocument;
  generationSessionId: string;
  roundId: string;
  roundIndex: number;
}): BatchPromptRequest {
  const responseSchema = buildBatchResponseSchema(
    input.template,
    input.generationSessionId,
    input.roundId,
    input.roundIndex,
  );
  const parts = buildRequestParts(
    input.template,
    input.rows,
    input.extraPrompt,
    input.roundId,
    input.generationSessionId,
    input.roundIndex,
    responseSchema,
  );
  return {
    goal: `为模板“${input.template.name}”生成第 ${input.roundIndex} 轮完整灵感表，并按指定 JSON schema 交付。`,
    acceptance_contract: {
      summary: "交付与冻结模板对应的完整灵感表。",
      criteria: [
        "在终态 proposal.summary 中交付可解析的完整表格 JSON，保持目标身份，每个原定行和列键各出现一次。",
      ],
    },
    context: {
      instructions: SYSTEM_INSTRUCTION,
      task_input: parts.taskInput,
      prompt_parts: parts.parts,
    },
    asset_bindings: parts.assetBindings,
    business_input: {
      generation_session_id: input.generationSessionId,
      round_id: input.roundId,
      template_revision: input.template.template_revision,
      row_count: input.rows.length,
      field_count: input.template.fields.length,
      has_images: parts.hasImages,
    },
    round_id: input.roundId,
    generation_session_id: input.generationSessionId,
  };
}

export function buildSingleRowPrompt(input: {
  template: TemplateDefinition;
  row: RowEntry;
  extraPrompt: RichDocument;
  generationSessionId: string;
  roundId: string;
  roundIndex: number;
  candidateRevision: number;
  rejectionReason?: string;
}): SingleRowPromptRequest {
  const responseSchema = buildSingleRowResponseSchema(
    input.template,
    input.generationSessionId,
    input.roundId,
    input.row.row_entry_id,
    input.candidateRevision,
  );
  const parts = buildRequestParts(
    input.template,
    [input.row],
    input.extraPrompt,
    input.roundId,
    input.generationSessionId,
    input.roundIndex,
    responseSchema,
  );
  return {
    goal: `重新生成“${input.row.label}”这一行灵感，并按指定 JSON schema 交付。`,
    acceptance_contract: {
      summary: "为同一张表中的指定行交付新候选。",
      criteria: [
        "在终态 proposal.summary 中交付可解析的单行 JSON，使用指定行、候选版本和全部原定列键。",
      ],
    },
    context: {
      instructions: SYSTEM_INSTRUCTION,
      task_input: parts.taskInput,
      prompt_parts: parts.parts,
    },
    asset_bindings: parts.assetBindings,
    business_input: {
      generation_session_id: input.generationSessionId,
      round_id: input.roundId,
      row_entry_id: input.row.row_entry_id,
      candidate_revision: input.candidateRevision,
      template_revision: input.template.template_revision,
      rejection_reason: input.rejectionReason ?? "",
      has_images: parts.hasImages,
    },
    round_id: input.roundId,
    generation_session_id: input.generationSessionId,
    row_entry_id: input.row.row_entry_id,
    candidate_revision: input.candidateRevision,
  };
}
