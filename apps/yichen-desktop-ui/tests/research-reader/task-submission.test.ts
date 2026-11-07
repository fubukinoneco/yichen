import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import * as React from "react";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { createDemoPackage, createSession, projectReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { bindTaskSources, changeTaskScope, defaultTaskDraft } from "../../../../components/system/yichen.research_reader/frontend/task-draft.js";
import { defaultQuestionOptions } from "../../../../components/system/yichen.research_reader/frontend/question-state.js";
import { ResearchReaderView } from "../../../../components/system/yichen.research_reader/frontend/view.js";
import type { ResearchReaderViewProps } from "../../../../components/system/yichen.research_reader/frontend/views/contracts.js";
import { presentReaderTaskSubmission, readerTaskSubmissionError } from "../../../../components/system/yichen.research_reader/frontend/views/task-submission.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

function viewProps(page: "overview" | "questions"): ResearchReaderViewProps {
  const pkg = createDemoPackage(), session = createSession(pkg), sources = projectReadingPackage(pkg, session).sources;
  const blocks = sources.flatMap(source => source.blocks.map(block => block.id));
  let draft = bindTaskSources(defaultTaskDraft(), sources);
  draft = changeTaskScope(changeTaskScope(draft, sources, "overview", blocks, true), sources, "detail", blocks, true);
  const noop = () => {}, asyncNoop = async () => {};
  return { package: pkg, session, page, busy: false, error: null, availability: { generation: true, questions: true, reason: null },
    questions: [], questionDraft: "Retain this question", questionOptions: defaultQuestionOptions(), answerPresentation: null, selectedQuestionId: null,
    taskDraft: draft, selectedEvidence: null, preparedSource: null, sourceProgress: null, storageState: "saved", lastExportPath: null,
    onQuestionDraft: noop, onQuestionOptions: noop, onSelectQuestion: noop, onAnswerPresentation: noop, onAnswerAction: noop,
    onTaskDraft: noop, onSelectEvidence: noop, onPrepareSource: asyncNoop, onCancelSource: noop, onClearSource: noop,
    onRetrySave: asyncNoop, onNavigate: noop, onAction: noop, onImport: asyncNoop, onExport: asyncNoop,
    onGenerate: asyncNoop, onAsk: asyncNoop, onDemo: noop };
}

test("the form boundary consumes synchronous and asynchronous errors without retrying or changing the original cause", async () => {
  const cause = new Error("reader.task.not_admitted"), presented: Array<string | null> = [];
  let calls = 0;
  const work = async () => { calls += 1; throw cause; };
  await assert.rejects(work(), value => value === cause);
  await presentReaderTaskSubmission(work, message => presented.push(message));
  assert.equal(calls, 2); assert.deepEqual(presented, [null, readerTaskSubmissionError(cause)]);
  await presentReaderTaskSubmission(() => { throw cause; }, message => presented.push(message));
  assert.deepEqual(presented.slice(-2), [null, readerTaskSubmissionError(cause)]);
  await presentReaderTaskSubmission(async () => {}, message => presented.push(message));
  assert.equal(presented.at(-1), null);
  const unknown = readerTaskSubmissionError(new Error("disk failure at C:\\private\\secret.txt"));
  assert.match(unknown, /未能确认/u); assert.match(unknown, /未确认任务已回滚或释放/u); assert.doesNotMatch(unknown, /secret|C:|请重试/u);
});

for (const page of ["overview", "questions"] as const) {
  test(`${page} presents a refused and an unknown submission in the actual form, with no unhandled rejection or automatic retry`, async () => {
    const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
    const previous = new Map<string, PropertyDescriptor | undefined>();
    for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document, HTMLElement: dom.window.HTMLElement, React, IS_REACT_ACT_ENVIRONMENT: true })) {
      previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
      Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
    }
    const doc = dom.window.document as Document, root = createRoot(doc.getElementById("root")!);
    const unhandled: unknown[] = [], listener = (cause: unknown) => unhandled.push(cause);
    process.on("unhandledRejection", listener);
    let calls = 0, cause: unknown = new Error("reader.task.not_admitted");
    const submit = async () => { calls += 1; if (cause) throw cause; };
    const props = { ...viewProps(page), onGenerate: submit, onAsk: submit };
    const render = () => act(async () => { root.render(createElement(ResearchReaderView, props)); });
    const submitForm = () => act(async () => { doc.querySelector("form")!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true })); });
    try {
      await render(); assert.equal(doc.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled, false);
      const textarea = doc.querySelector<HTMLTextAreaElement>("textarea")!, retained = textarea.value;
      await submitForm();
      assert.equal(doc.querySelector('[role="alert"]')?.textContent, readerTaskSubmissionError(cause)); assert.equal(calls, 1);
      assert.equal(textarea.value, retained);
      cause = Object.assign(new Error("Desktop runtime command failed"), { code: "transport.unavailable" });
      await submitForm(); assert.equal(calls, 2);
      assert.equal(doc.querySelector('[role="alert"]')?.textContent, readerTaskSubmissionError(cause));
      assert.match(doc.querySelector('[role="alert"]')!.textContent!, /未能确认/u);
      cause = null; await submitForm(); assert.equal(calls, 3); assert.equal(doc.querySelector('[role="alert"]'), null);
      props.availability = { generation: false, questions: false, reason: "Not verified" };
      await render(); await submitForm(); assert.equal(calls, 3, "the presentation boundary must not bypass unavailable AI");
      await new Promise<void>(resolve => setImmediate(resolve)); assert.deepEqual(unhandled, []);
    } finally {
      await act(async () => { root.unmount(); }); dom.window.close(); process.off("unhandledRejection", listener);
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  });
}
