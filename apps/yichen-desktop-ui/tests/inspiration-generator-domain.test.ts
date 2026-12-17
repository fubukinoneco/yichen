import assert from "node:assert/strict";
import test from "node:test";

import {
  cloneTemplate,
  textDocument,
} from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import { buildBatchPrompt } from "../../../components/system/yichen.inspiration_generator/frontend/prompt-builder.js";
import { validateBatchResponse } from "../../../components/system/yichen.inspiration_generator/frontend/result-validator.js";
import {
  BUILT_IN_TEMPLATES,
  NOVEL_CHARACTER_TEMPLATE,
  validateTemplate,
} from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";

test("built-in templates satisfy the frozen template contract", () => {
  for (const template of BUILT_IN_TEMPLATES) {
    assert.deepEqual(validateTemplate(template), [], template.name);
  }
});

test("the default novel-people template groups familiar roles around concrete story prompts", () => {
  const template = NOVEL_CHARACTER_TEMPLATE;
  assert.equal(template.name, "小说人物");
  assert.equal(template.row_axis.label, "人物类型");
  assert.deepEqual(template.row_axis.entries.map((entry) => entry.label), ["主角", "搭档", "对手", "关键配角"]);
  assert.deepEqual(template.fields.map((field) => field.label), [
    "姓名", "身份", "想做什么", "遇到的麻烦", "重要的人", "第一次出场",
  ]);
});

test("template validation rejects an unknown combination placeholder", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.combination_pattern = "{姓名}\n{不存在的字段}";
  assert.match(validateTemplate(template).join(" "), /未知占位符/u);
});

test("one batch task contains the complete goal, acceptance contract, and business input", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 2);
  template.fields = template.fields.slice(0, 2);
  template.combination_pattern = "{姓名}｜{人物类型}\n{身份}";
  const request = buildBatchPrompt({
    template,
    rows: template.row_axis.entries,
    extraPrompt: textDocument("更偏向悬疑故事"),
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.match(request.goal, /灵感表/u);
  assert.equal(request.acceptance_contract.criteria.length, 1, "table structure is the only mandatory acceptance criterion");
  const { response_schema } = request.context.task_input as unknown as {
    response_schema: { required: string[]; properties: { rows: {
      minItems: number;
      maxItems: number;
      items: { properties: {
        row_entry_id: { enum: string[] };
        values: { additionalProperties: boolean; required: string[]; properties: Record<string, { type: string }> };
      } };
    } } };
  };
  assert.deepEqual(response_schema.required, ["schema_version", "generation_session_id", "round_id", "round_index", "rows"]);
  const { rows } = response_schema.properties;
  const { row_entry_id, values } = rows.items.properties;
  assert.equal(rows.minItems, 2);
  assert.equal(rows.maxItems, 2);
  assert.deepEqual(row_entry_id.enum, template.row_axis.entries.map((row) => row.row_entry_id));
  assert.equal(values.additionalProperties, false);
  assert.deepEqual(values.required, template.fields.map((field) => field.field_id));
  assert.deepEqual(Object.keys(values.properties), values.required);
  for (const column of Object.values(values.properties)) {
    assert.equal(column.type, "string");
    assert.equal("minLength" in column, false);
    assert.equal("maxLength" in column, false);
  }
  assert.equal(request.business_input.row_count, 2);
  assert.equal(request.business_input.field_count, 2);
  assert.equal(JSON.stringify(request).includes("assistant"), false);
  assert.equal("messages" in request.context, false);
  const instructions = request.context.instructions;
  assert.equal(typeof instructions, "string");
  if (typeof instructions !== "string") return;
  assert.equal(instructions.includes("你是"), false);
  assert.match(instructions, /16384/u);
  assert.match(instructions, /context\.task_input\.response_schema/u);
  assert.match(instructions, /proposal\.summary[^\n]*result_summary/u);
  assert.match(instructions, /单元格可以填空字符串/u);
  assert.doesNotMatch(instructions, /只写唯一字符串/u);
});

test("checks of delivery structure stay within the original task", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{姓名}";
  const row = template.row_axis.entries[0];
  assert.ok(row);
  const request = buildBatchPrompt({
    template,
    rows: [row],
    extraPrompt: textDocument(""),
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.equal(JSON.stringify(request).includes("repair_hints"), false);
  assert.match(String(request.context.instructions), /提交前自行.*核对/u);
});

test("batch validation normalizes model row order to the frozen template order", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 2);
  template.fields = template.fields.slice(0, 2);
  template.combination_pattern = "{姓名}｜{人物类型}\n{身份}";
  const [first, second] = template.row_axis.entries;
  assert.ok(first && second);
  const values = (name: string) => ({
    character_name: name,
    identity: "临时工",
  });
  const raw = JSON.stringify({
    schema_version: "1",
    generation_session_id: "session_1",
    round_id: "round_1",
    round_index: 1,
    rows: [
      { row_entry_id: second.row_entry_id, values: values("第二位") },
      { row_entry_id: first.row_entry_id, values: values("第一位") },
    ],
  });
  const result = validateBatchResponse({
    raw,
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.equal(result.ok, true);
  if (!result.ok) return;
  assert.deepEqual(
    result.rows.map((row) => row.row_entry_id),
    [first.row_entry_id, second.row_entry_id],
  );
});

test("batch validation reports the actual unknown field key", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{姓名}";
  const row = template.row_axis.entries[0];
  assert.ok(row);
  const raw = JSON.stringify({
    schema_version: "1",
    generation_session_id: "session_1",
    round_id: "round_1",
    round_index: 1,
    rows: [{ row_entry_id: row.row_entry_id, values: { surprise: "x" } }],
  });
  const result = validateBatchResponse({
    raw,
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(
    result.issues.some(
      (issue) =>
        issue.code === "unknown_field" && issue.field_id === "surprise",
    ),
    true,
  );
});

test("aligned sparse cells and model text pass without normalization or per-column length enforcement", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 3);
  template.fields = template.fields.slice(0, 2).map((field) => ({ ...field, max_length: 4 }));
  template.combination_pattern = "{姓名}";
  const cells = [
    { character_name: "", identity: "暂无" },
    { character_name: "null", identity: "  first\tline\r\nsecond line  " },
    { character_name: " \t ", identity: "" },
  ];
  const result = validateBatchResponse({
    raw: JSON.stringify({
      schema_version: "1",
      generation_session_id: "session_1",
      round_id: "round_1",
      round_index: 1,
      rows: template.row_axis.entries.map(({ row_entry_id }, index) => ({ row_entry_id, values: cells[index] })),
    }),
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.ok(result.ok, result.ok ? undefined : JSON.stringify(result.issues));
  assert.deepEqual(result.rows.map(({ row_entry_id }) => row_entry_id), template.row_axis.entries.map(({ row_entry_id }) => row_entry_id));
  assert.deepEqual(result.rows.map(({ values }) => values), cells);
  assert.ok(result.rows.every(({ status }) => status === "valid"));
  assert.deepEqual(result.rows.map(({ combined_text }) => combined_text), cells.map(({ character_name }) => character_name));
});

test("empty text is not a license to accept a damaged table shell or misplaced cells", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 2);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{姓名}";
  const [first, second] = template.row_axis.entries.map(({ row_entry_id }) => ({ row_entry_id, values: { character_name: "" } }));
  assert.ok(first && second);
  const table = {
    schema_version: "1",
    generation_session_id: "session_1",
    round_id: "round_1",
    round_index: 1,
    rows: [first, second],
  };
  for (const [name, raw] of [
    ["truncated JSON", JSON.stringify(table).slice(0, -1)],
    ["foreign round", JSON.stringify({ ...table, round_id: "another_round" })],
    ["missing row", JSON.stringify({ ...table, rows: [first] })],
    ["foreign row", JSON.stringify({ ...table, rows: [first, { ...second, row_entry_id: "foreign" }] })],
    ["duplicate row", JSON.stringify({ ...table, rows: [first, first] })],
    ["missing column", JSON.stringify({ ...table, rows: [first, { ...second, values: {} }] })],
    ["non-text cell", JSON.stringify({ ...table, rows: [first, { ...second, values: { character_name: null } }] })],
    ["escaped lone surrogate", JSON.stringify({ ...table, rows: [first, { ...second, values: { character_name: "\ud800" } }] })],
  ] as const) {
    const result = validateBatchResponse({ raw, template, generationSessionId: "session_1", roundId: "round_1", roundIndex: 1 });
    assert.equal(result.ok, false, name);
  }
});

test("template validation rejects a table whose minimum result cannot fit", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  const sourceField = template.fields[0];
  const sourceRow = template.row_axis.entries[0];
  assert.ok(sourceField);
  assert.ok(sourceRow);
  template.fields = Array.from({ length: 32 }, (_, index) => ({
    ...sourceField,
    field_id: `field_${index}_${"x".repeat(110)}`,
    label: `大字段${index}`,
    order: index,
  }));
  template.row_axis.entries = Array.from({ length: 64 }, (_, index) => ({
    ...sourceRow,
    row_entry_id: `row_${index}_${"x".repeat(112)}`,
    label: `大行${index}`,
    order: index,
  }));
  const firstField = template.fields[0];
  assert.ok(firstField);
  template.combination_pattern = `{${template.row_axis.label}}\n{${firstField.label}}`;
  assert.match(
    validateTemplate(template).join(" "),
    /最小合法结果也会超过工作台上限/u,
  );
});

test("an already received table is not rejected or truncated by a second transport limit", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{姓名}";
  const row = template.row_axis.entries[0];
  assert.ok(row);
  const text = "\u{20000}".repeat(16_385);
  const result = validateBatchResponse({
    raw: JSON.stringify({
      schema_version: "1",
      generation_session_id: "session_1",
      round_id: "round_1",
      round_index: 1,
      rows: [{ row_entry_id: row.row_entry_id, values: { character_name: text } }],
    }),
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.ok(result.ok, result.ok ? undefined : JSON.stringify(result.issues));
  assert.equal(result.rows[0]?.values.character_name, text);
  assert.equal(result.rows[0]?.combined_text, text);
});

test("combination expansion is rejected before joining an oversized string", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = Array.from(
    { length: 200 },
    () => "{姓名}",
  ).join("");
  const row = template.row_axis.entries[0];
  assert.ok(row);
  const raw = JSON.stringify({
    schema_version: "1",
    generation_session_id: "session_1",
    round_id: "round_1",
    round_index: 1,
    rows: [
      {
        row_entry_id: row.row_entry_id,
        values: { character_name: "边界测试" },
      },
    ],
  });
  const result = validateBatchResponse({
    raw,
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
    maxCombinedBytes: 64,
  });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(
    result.issues.some((item) => item.code === "result_too_large"),
    true,
  );
});
