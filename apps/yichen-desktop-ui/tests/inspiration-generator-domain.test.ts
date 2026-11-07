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

test("template validation rejects an unknown combination placeholder", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.combination_pattern = "{角色名}\n{不存在的字段}";
  assert.match(validateTemplate(template).join(" "), /未知占位符/u);
});

test("one batch task contains the complete goal, acceptance contract, and business input", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 2);
  template.fields = template.fields.slice(0, 2);
  template.combination_pattern = "{角色名}｜{文化原型}\n{年龄阶段}";
  const request = buildBatchPrompt({
    template,
    rows: template.row_axis.entries,
    extraPrompt: textDocument("更偏向悬疑故事"),
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
  });
  assert.match(request.goal, /完整灵感表/u);
  assert.equal(request.acceptance_contract.criteria.length, 3);
  assert.equal(
    JSON.stringify(request.context).includes("response_schema"),
    true,
  );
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
  assert.match(instructions, /proposal\.summary/u);
  assert.match(instructions, /原样作为 result_summary/u);
  assert.match(instructions, /不要创建名为 result_summary 的协议字段/u);
  assert.match(instructions, /业务 JSON 自己的 schema_version 必须保留/u);
  assert.match(instructions, /可选字段没有可用内容时只写唯一字符串“暂无”/u);
  assert.match(instructions, /典型反例/u);
});

test("task leaves self-review inside the agent lifecycle without repair hints", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{角色名}";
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
  assert.match(String(request.context.instructions), /自行检查结果/u);
  assert.match(request.acceptance_contract.summary, /自行复核/u);
});

test("batch validation normalizes model row order to the frozen template order", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 2);
  template.fields = template.fields.slice(0, 2);
  template.combination_pattern = "{角色名}｜{文化原型}\n{年龄阶段}";
  const [first, second] = template.row_axis.entries;
  assert.ok(first && second);
  const values = (name: string) => ({
    character_name: name,
    age_stage: "青年，约二十五岁",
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
  template.combination_pattern = "{角色名}";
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

test("optional missing sentinel lowers at the inspiration boundary", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 2).map((field, index) => ({
    ...field,
    required: index === 0 ? false : field.required,
  }));
  template.combination_pattern = "{角色名} {年龄阶段}";
  const row = template.row_axis.entries[0];
  const field = template.fields[0];
  const requiredField = template.fields[1];
  assert.ok(row && field && requiredField);
  const raw = JSON.stringify({
    schema_version: "1",
    generation_session_id: "session_1",
    round_id: "round_1",
    round_index: 1,
    rows: [
      {
        row_entry_id: row.row_entry_id,
        values: {
          [field.field_id]: "暂无",
          [requiredField.field_id]: "青年",
        },
      },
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
  assert.equal(result.rows[0]?.values[field.field_id], "");
});

test("required fields and ambiguous missing encodings are rejected actionably", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{角色名}";
  const row = template.row_axis.entries[0];
  const field = template.fields[0];
  assert.ok(row && field);
  const validate = (value: string) =>
    validateBatchResponse({
      raw: JSON.stringify({
        schema_version: "1",
        generation_session_id: "session_1",
        round_id: "round_1",
        round_index: 1,
        rows: [
          {
            row_entry_id: row.row_entry_id,
            values: { [field.field_id]: value },
          },
        ],
      }),
      template,
      generationSessionId: "session_1",
      roundId: "round_1",
      roundIndex: 1,
    });
  const requiredSentinel = validate("暂无");
  assert.equal(requiredSentinel.ok, false);
  if (!requiredSentinel.ok) {
    assert.equal(requiredSentinel.issues[0]?.code, "required_empty");
    assert.equal(requiredSentinel.issues[0]?.field_id, field.field_id);
  }
  const stringNull = validate("null");
  assert.equal(stringNull.ok, false);
  if (!stringNull.ok) {
    assert.equal(stringNull.issues[0]?.code, "value_type");
    assert.match(stringNull.issues[0]?.message ?? "", /暂无/u);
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

test("batch validation rejects output beyond the terminal summary contract", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = "{角色名}";
  const result = validateBatchResponse({
    raw: `{"padding":"${"x".repeat(128)}"}`,
    template,
    generationSessionId: "session_1",
    roundId: "round_1",
    roundIndex: 1,
    maxRawCharacters: 64,
  });
  assert.equal(result.ok, false);
  if (result.ok) return;
  assert.equal(result.issues[0]?.code, "result_too_large");
});

test("combination expansion is rejected before joining an oversized string", () => {
  const template = cloneTemplate(NOVEL_CHARACTER_TEMPLATE);
  template.row_axis.entries = template.row_axis.entries.slice(0, 1);
  template.fields = template.fields.slice(0, 1);
  template.combination_pattern = Array.from(
    { length: 200 },
    () => "{角色名}",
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
