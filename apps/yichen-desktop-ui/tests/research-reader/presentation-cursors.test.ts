import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import * as React from "react";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { ResearchReaderView } from "../../../../components/system/yichen.research_reader/frontend/view.js";
import type { ResearchReaderViewProps } from "../../../../components/system/yichen.research_reader/frontend/views/contracts.js";
import { controllerFixture } from "./test-ports.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("mode controls only switch views, while unit-location controls explicitly move the other cursor", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document, HTMLElement: dom.window.HTMLElement, React, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const doc = dom.window.document as Document, root = createRoot(doc.getElementById("root")!);
  const f = controllerFixture(), controller = f.controller;
  const noop = () => {}, asyncNoop = async () => {};
  const props = (): ResearchReaderViewProps => ({ ...controller.getSnapshot(), availability: controller.aiAvailability(),
    onQuestionDraft: noop, onQuestionOptions: noop, onSelectQuestion: noop, onAnswerPresentation: noop, onAnswerAction: noop,
    onTaskDraft: noop, onSelectEvidence: noop, onPrepareSource: asyncNoop, onCancelSource: noop, onClearSource: noop,
    onRetrySave: asyncNoop, onNavigate: controller.navigate, onAction: controller.act,
    onImport: asyncNoop, onExport: asyncNoop, onGenerate: asyncNoop, onAsk: asyncNoop, onDemo: noop });
  const render = () => act(async () => { root.render(createElement(ResearchReaderView, props())); });
  const click = async (button: HTMLButtonElement | undefined | null) => {
    assert.ok(button); assert.equal(button.disabled, false);
    await act(async () => { button.click(); }); await render();
  };
  const mode = (label: string) => Array.from(doc.querySelectorAll<HTMLButtonElement>(".rr-mode-switch button")).find(button => button.textContent === label);
  try {
    await controller.initialize(); await controller.useDemo("academic");
    controller.navigate("visual_novel"); controller.act({ type: "advance" });
    controller.act({ type: "slide", slideId: "slide3" }); controller.act({ type: "slide_step", direction: 1 });
    const initial = structuredClone(controller.getSnapshot().session);
    await render();
    await click(mode("课件"));
    assert.equal(controller.getSnapshot().page, "courseware"); assert.deepEqual(controller.getSnapshot().session, initial);
    assert.equal(doc.querySelector(".rr-app-footer > span")?.textContent, controller.getSnapshot().package.units[2]!.title);
    await click(mode("视觉小说"));
    assert.deepEqual(controller.getSnapshot().session, initial);
    assert.equal(doc.querySelector(".rr-app-footer > span")?.textContent, controller.getSnapshot().package.units[1]!.title);
    await click(doc.querySelector<HTMLButtonElement>('button[aria-label="定位到本单元课件首页"]'));
    const located = controller.getSnapshot().session;
    assert.equal(controller.getSnapshot().page, "courseware"); assert.equal(located.slideId, "slide2"); assert.equal(located.slideStep, 0);
    assert.deepEqual({ ...located, slideId: initial.slideId, slideStep: initial.slideStep }, initial);
    controller.act({ type: "slide", slideId: "slide3" }); controller.act({ type: "slide_step", direction: 1 }); await render();
    const beforeStart = structuredClone(controller.getSnapshot().session);
    await click(doc.querySelector<HTMLButtonElement>('button[aria-label="从本单元开始阅读"]'));
    const started = controller.getSnapshot().session;
    assert.equal(controller.getSnapshot().page, "visual_novel"); assert.equal(started.unitId, "u3"); assert.equal(started.sceneId, "branch_limit");
    assert.equal(started.slideId, beforeStart.slideId); assert.equal(started.slideStep, beforeStart.slideStep);
    assert.deepEqual(started.choices, beforeStart.choices); assert.deepEqual(started.attempts, beforeStart.attempts); assert.deepEqual(started.readSceneIds, beforeStart.readSceneIds);
    await click(mode("课件")); assert.deepEqual(controller.getSnapshot().session, started);
    assert.equal(f.taskCalls(), 0);
  } finally {
    await act(async () => { root.unmount(); }); await controller.dispose(); dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
