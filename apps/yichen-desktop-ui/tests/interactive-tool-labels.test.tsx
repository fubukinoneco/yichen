import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { InteractiveActiveTools, InteractiveMessages } from "../src/modules/conversation/interactive-messages.js";
import { InteractiveTimeline } from "../src/modules/conversation/interactive-timeline.js";
import { emptyInteractiveTranscript, interactiveToolKey, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveEventPage } from "../src/platform/interactive-conversation-runtime.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const turn = { turn_id: id(1), turn_epoch: id(2) };
const material = { ...turn, effect_id: id(3), descriptor_ref: "workbench.common.sequence-skill-material.v1" };
const inspect = { ...turn, effect_id: id(4), descriptor_ref: "workbench.common.conversation-engineering.notes-inspect.v1" };
const readPage = { ...turn, effect_id: id(5), descriptor_ref: "tool-package:5c665bd5c23846a345949c5e5ccf565990007f4255d777f2734012442d7836dc" };
const unknownPackage = { ...turn, effect_id: id(6), descriptor_ref: readPage.descriptor_ref.slice(0, -1) + "d" };
const unknownOther = { ...turn, effect_id: id(7), descriptor_ref: inspect.descriptor_ref.replace(/v1$/u, "v2") };

function history(frames: readonly [string, object][]) {
  const events = frames.map(([kind, payload], index) => ({ version: 1, sequence: index + 1, event_id: id(40 + index), kind, payload }));
  return mergeInteractiveEvents(emptyInteractiveTranscript(), checkedInteractiveEventPage({
    events, next_sequence: events.length, has_more: false, tail_incomplete: false,
  }, 0, 30));
}

test("confirmed tool labels replace raw references in history and active activity without changing their outcomes", () => {
  const projection = history([
    ["tool.state", { ...material, state: "completed" }],
    ["tool.state", { ...inspect, state: "running" }],
    ["item.completed", { ...turn, item_id: id(20), item_type: "tool_result", call_id: readPage.effect_id,
      descriptor_ref: readPage.descriptor_ref, status: "completed" }],
    ["tool.state", { ...unknownPackage, state: "unknown" }],
    ["tool.state", { ...unknownOther, state: "denied", reason_code: "policy_denied", display_name: "Unestablished name" }],
  ]);
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const markup = renderToStaticMarkup(<><InteractiveMessages rows={projection.rows} />
    <InteractiveActiveTools rows={[...projection.activeTools.values()]} onOpen={() => true} /></>);
  const dom = new JSDOM(markup);
  try {
    const document = dom.window.document as Document;
    for (const [tool, label, status] of [
      [material, "精读序轨 Skill 材料", "已完成"],
      [inspect, "识别待整理的笔记", "执行中"],
      [readPage, "读取笔记页面或局部图像", "已完成"],
      [unknownPackage, "工具包工具", "结果未确认"],
      [unknownOther, "工具调用", "当前权限或策略不允许，未执行"],
    ] as const) {
      const key = interactiveToolKey(turn, tool.effect_id);
      assert.equal(projection.toolNames.get(key), tool.descriptor_ref);
      const row = document.querySelector(`[data-interactive-record="${key}"]`);
      assert.equal(row?.querySelector(":scope > span")?.textContent, label);
      assert.equal(row?.querySelector(":scope > small")?.textContent, status);
      const disclosure = row?.querySelector<HTMLDetailsElement>("details.interactive-tool-reference");
      assert.ok(disclosure && !disclosure.open);
      const summary = disclosure.querySelector<HTMLElement>('summary[aria-label="查看工具标识"]');
      assert.ok(summary);
      summary.click();
      assert.equal(disclosure.open, true);
      assert.equal(disclosure.querySelector("code")?.textContent, tool.descriptor_ref);
    }
    assert.equal(document.querySelector(".interactive-session__active-tools button")?.textContent, "识别待整理的笔记执行中");
    assert.doesNotMatch(markup, /Unestablished name/u);
  } finally {
    dom.window.close();
  }
});

test("the tool timeline displays the same label and keeps the actionable reference out of the row text", () => {
  const projection = history([
    ["tool.state", { ...readPage, state: "completed" }],
    ["timing.segment", { ...turn, segment_id: id(30), clock_epoch: id(31), kind: "tool", state: "completed", outcome: "succeeded",
      start_unix_ms: 1_750_000_000_000, start_offset_ms: 1_000, end_offset_ms: 1_100, duration_ms: 100,
      tool_effect_id: readPage.effect_id, tool_attempt_id: id(32) }],
  ]);
  const markup = renderToStaticMarkup(<InteractiveTimeline projection={{ ...projection, coverage: "current", openRecord: () => true }} onToolOpened={() => {}} />);
  assert.match(markup, /工具执行<small>读取笔记页面或局部图像<\/small>/u);
  assert.doesNotMatch(markup, /tool-package:/u);
  assert.match(markup, /interactive-timeline__state">0\.1 秒/u);
});
