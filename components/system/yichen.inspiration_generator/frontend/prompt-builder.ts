import type {
  ComponentWorkbenchAssetBinding,
  ComponentWorkbenchJsonObject,
  ComponentWorkbenchJsonValue,
} from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import {
  type RichDocument,
  type RowEntry,
  richDocumentToPlainText,
  sortFields,
  sortRowEntries,
  type TemplateDefinition,
} from "./model.js";

export type WorkbenchContentPart =
  | { type: "text"; text: string }
  | { type: "asset_ref"; asset_id: string };

export interface BatchPromptRequest {
  goal: string;
  acceptance_contract: {
    summary: string;
    criteria: string[];
    forbidden_outcomes: string[];
  };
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
  "自主完成以下整轮灵感生成任务，并在完成前自行检查结果。",
  "本任务的完整输入位于 context.task_input，业务 JSON schema 的准确位置是 context.task_input.response_schema。",
  "遵守工作台外层 kind/proposal 协议。完成时选择 kind=terminal，将完整灵感表 JSON 序列化为字符串，填写在 proposal.summary 中；工作台会将这个字符串原样作为 result_summary 交给组件。不要创建名为 result_summary 的协议字段。",
  '双层编码示例：若业务结果为 {"rows":[]}，外层的 summary 字段应写成 "summary":"{\\"rows\\":[]}"。这只是编码示例，实际必须填写全部规定的根字段、行和字段，不能交付这个空示例。',
  "proposal.summary 字符串内部只能是完整业务 JSON，不要 Markdown 代码围栏、解释或‘已生成’的完成声明。业务 JSON 自己的 schema_version 必须保留。",
  "在提交 completed 前，对你实际准备返回的 proposal.summary 字符串进行逐项自检：能够解析，身份和轮次准确，全部行和字段齐全。自检不能指向未交付的草稿，也不能只说‘之后会生成’或‘已经检查’。未实际生成完整内容时继续当前任务，不要宣称成功。",
  "完整 proposal.summary 不得超过 16384 个字符。",
  "严格使用输入中的 row_entry_id 和 field_id，不得增删、重命名或改写身份。",
  "必填字段必须填写实际内容；可选字段没有可用内容时只写唯一字符串“暂无”。",
  '正例：可选字段没有内容时写 {"field_id":"暂无"}。典型反例：省略字段，或写 null、"null"、""、[]、{}。',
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
    missing_value: field.required ? "不允许缺失" : "暂无",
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
    fields.map((field) => [
      field.field_id,
      {
        type: "string",
        minLength: 1,
        maxLength: field.required
          ? field.max_length
          : Math.max(field.max_length, "暂无".length),
        description: field.required
          ? `必填；填写实际内容，最长 ${field.max_length} 字符，不得写“暂无”。`
          : `可选；没有可用内容时只写“暂无”；实际内容最长 ${field.max_length} 字符。`,
      },
    ]),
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
      summary:
        "生成并自行复核一张身份、字段和数量均符合输入 schema 的完整灵感表。",
      criteria: [
        "覆盖全部 row_entry_id，且每行只出现一次。",
        "每行包含全部 field_id，值为满足长度要求的非空字符串。",
        "终态 proposal.summary 实际包含可直接解析且完全符合 context.task_input.response_schema 的完整 JSON 字符串，工作台原样投影为 result_summary；不是完成声明。",
      ],
      forbidden_outcomes: [
        "不得输出 Markdown 代码围栏或 JSON 之外的解释文字。",
        "不得省略、增添或改写 row_entry_id 和 field_id。",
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
      summary: "重新生成并自行复核指定行的完整字段。",
      criteria: [
        "只交付指定 row_entry_id 和 candidate_revision。",
        "包含全部 field_id，值为满足长度要求的非空字符串。",
        "终态 proposal.summary 实际包含可直接解析且完全符合 context.task_input.response_schema 的完整 JSON 字符串，工作台原样投影为 result_summary；不是完成声明。",
      ],
      forbidden_outcomes: [
        "不得输出 Markdown 代码围栏或 JSON 之外的解释文字。",
        "不得改写 row_entry_id、candidate_revision 或 field_id。",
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
      rejection_reason: (input.rejectionReason ?? "").slice(0, 160),
      has_images: parts.hasImages,
    },
    round_id: input.roundId,
    generation_session_id: input.generationSessionId,
    row_entry_id: input.row.row_entry_id,
    candidate_revision: input.candidateRevision,
  };
}
