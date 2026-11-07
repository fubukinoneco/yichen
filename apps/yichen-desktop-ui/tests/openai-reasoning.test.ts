import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";
import { runInNewContext } from "node:vm";
import {
  hasOpenAIReasoningProfile,
  openAIReasoningOptions,
  readOpenAIReasoning,
  writeOpenAIReasoning,
} from "../src/components/settings/openai-reasoning.js";

const nativeSource = readFileSync(resolve(process.cwd(), "core/beichen_hub/native_ui/model.js"), "utf8")
  .split("function personalityModelSaveRevision(", 1)[0];
const native = runInNewContext(`${nativeSource}\n({openAIReasoningOptions,readOpenAIReasoning,writeOpenAIReasoning})`) as {
  openAIReasoningOptions: typeof openAIReasoningOptions;
  readOpenAIReasoning: typeof readOpenAIReasoning;
  writeOpenAIReasoning: typeof writeOpenAIReasoning;
};
const implementations = { desktop: { openAIReasoningOptions, readOpenAIReasoning, writeOpenAIReasoning }, native };
const parameters = {
  temperature: 0.2,
  top_p: 0.9,
  keep_false: false,
  keep_zero: 0,
  keep_list: ["one", 2, false],
  reasoning: { summary: "auto", mode: "fixture-mode", effort: "high" },
  reasoning_effort: "high",
};

for (const [name, helper] of Object.entries(implementations)) {
  test(`${name}: empty configuration remains off without creating parameters`, () => {
    for (const text of ["", "{}", '{"temperature":0.2}']) {
      const state = helper.readOpenAIReasoning(text);
      assert.equal(state.enabled, false);
      assert.equal(state.error, "");
      assert.equal(state.effort, "medium");
      assert.deepEqual(JSON.parse(helper.writeOpenAIReasoning(text, false, "none")), JSON.parse(text || "{}"));
    }
  });

  test(`${name}: nulls, non-objects, invalid JSON, and invalid effort values disable editing`, () => {
    for (const text of ["null", "[]", "false", "1", '"text"', "{", '{"reasoning":null}', '{"reasoning":[]}', '{"reasoning":false}', '{"reasoning":{"effort":null}}', '{"reasoning_effort":false}', '{"reasoning_effort":""}']) {
      const state = helper.readOpenAIReasoning(text);
      assert.equal(state.parameters, null, text);
      assert.equal(state.enabled, false, text);
      assert.ok(state.error.length > 0, text);
      assert.throws(() => helper.writeOpenAIReasoning(text, false, "medium"), text);
      assert.throws(() => helper.writeOpenAIReasoning(text, true, "medium"), text);
    }
  });

  test(`${name}: conflicting legacy and nested effort cannot be rewritten`, () => {
    const text = JSON.stringify({ ...parameters, reasoning_effort: "low" });
    assert.equal(helper.readOpenAIReasoning(text).parameters, null);
    assert.throws(() => helper.writeOpenAIReasoning(text, true, "medium"));
    assert.throws(() => helper.writeOpenAIReasoning(text, false, "none"));
    assert.equal(JSON.parse(text).reasoning_effort, "low");
  });

  test(`${name}: legacy and equal dual keys canonicalize without losing unrelated parameters`, () => {
    for (const input of [parameters, { ...parameters, reasoning: { summary: "auto", mode: "fixture-mode" } }]) {
      const state = helper.readOpenAIReasoning(JSON.stringify(input));
      assert.equal(state.enabled, true);
      assert.equal(state.effort, "high");
      const output = JSON.parse(helper.writeOpenAIReasoning(JSON.stringify(input), true, "xhigh"));
      const { reasoning_effort: ignored, ...expected } = parameters;
      assert.deepEqual(output, { ...expected, reasoning: { ...expected.reasoning, effort: "xhigh" } });
    }
  });

  test(`${name}: false removes both keys while explicit none remains an enabled effort`, () => {
    const text = JSON.stringify(parameters);
    const off = JSON.parse(helper.writeOpenAIReasoning(text, false, "none"));
    const { reasoning_effort: ignored, ...expected } = parameters;
    assert.deepEqual(off, { ...expected, reasoning: { summary: "auto", mode: "fixture-mode" } });
    assert.equal(helper.readOpenAIReasoning(JSON.stringify(off)).enabled, false);
    const none = JSON.parse(helper.writeOpenAIReasoning(text, true, "none"));
    assert.equal(none.reasoning.effort, "none");
    assert.equal("reasoning_effort" in none, false);
    assert.equal(helper.readOpenAIReasoning(JSON.stringify(none)).enabled, true);
    assert.deepEqual(JSON.parse(text), parameters);
    assert.deepEqual(JSON.parse(helper.writeOpenAIReasoning('{"reasoning":{"effort":"high"}}', false, "none")), {});
  });

  test(`${name}: model families and dated snapshots expose the same bounded options`, () => {
    for (const model of ["gpt-6-astra", "gpt-6.1-sol"]) {
      for (const value of [model, `${model}-2026-10-01`]) {
        assert.deepEqual(Array.from(helper.openAIReasoningOptions(value)), ["low", "medium", "high", "xhigh", "max"]);
      }
    }
    assert.deepEqual(Array.from(helper.openAIReasoningOptions("gpt-6.1-terra")), ["none", "low", "medium", "high", "xhigh", "max"]);
    assert.deepEqual(Array.from(helper.openAIReasoningOptions("gpt-6.1-terra-2026-10-01")), ["none", "low", "medium", "high", "xhigh", "max"]);
    assert.deepEqual(Array.from(helper.openAIReasoningOptions("custom-model")), ["none", "minimal", "low", "medium", "high", "xhigh", "max"]);
    const custom = '{"reasoning":{"effort":"custom-effort","summary":"auto"},"temperature":0.2}';
    assert.equal(helper.readOpenAIReasoning(custom).effort, "custom-effort");
    assert.deepEqual(JSON.parse(helper.writeOpenAIReasoning(custom, true, "custom-effort")), JSON.parse(custom));
  });
}

test("profile detection does not invent a known family for arbitrary model names", () => {
  for (const model of ["gpt-6-astra", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6.1-sol-2026-10-01"]) assert.equal(hasOpenAIReasoningProfile(model), true);
  for (const model of ["custom-model", "gpt-6.1-sol-extra", "gpt-6.1-sol-2026-1-01", ""]) assert.equal(hasOpenAIReasoningProfile(model), false);
});
