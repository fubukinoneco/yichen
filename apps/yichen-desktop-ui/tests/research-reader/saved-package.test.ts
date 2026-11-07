import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import * as React from "react";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { controllerFixture } from "./test-ports.js";
import { parseReadingFile, serializeReadingFile } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { saveReadingPackage } from "../../../../components/system/yichen.research_reader/frontend/host-ports.js";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { ResearchReaderView } from "../../../../components/system/yichen.research_reader/frontend/view.js";
import { EmptyReadingWorkspace } from "../../../../components/system/yichen.research_reader/frontend/views/source-preparation.js";
import { changeTaskScope } from "../../../../components/system/yichen.research_reader/frontend/task-draft.js";

function confirmTaskScope(fixture: ReturnType<typeof controllerFixture>) {
  const state = fixture.controller.getSnapshot(), sources = state.package.sources;
  const blocks = sources.flatMap(source => source.blocks.map(block => block.id));
  fixture.controller.setTaskDraft(changeTaskScope(changeTaskScope(state.taskDraft, sources, "overview", blocks, true), sources, "detail", blocks, true));
}

test("two instances save independent resource files which a new empty instance can open without old working state or Tasks", async () => {
  const resources = new Map<string, Uint8Array>();
  const first = controllerFixture(undefined, "saved-reader-first"), second = controllerFixture(undefined, "saved-reader-second");
  const fixtures = [first, second];
  for (const [index, fixture] of fixtures.entries()) {
    fixture.setPackageSaver(text => saveReadingPackage({ saveResourceFile: async request => {
      const bytes = Uint8Array.from(request.bytes), sha256 = createHash("sha256").update(bytes).digest("hex");
      const relativePath = `resource-data/test-person/yichen.research_reader/${sha256}/${request.suggested_name}`;
      const previous = resources.get(relativePath);
      if (previous) assert.deepEqual(previous, bytes);
      resources.set(relativePath, bytes);
      return { file: { status: "saved", display_name: request.suggested_name, size_bytes: bytes.byteLength, failure: null, message_key: "system_file_picker.resource_file.saved" }, relative_path: relativePath, sha256 };
    } }, text));
    await fixture.controller.initialize();
    fixture.setImport(JSON.stringify(createDemoPackage(index === 0 ? "academic" : "textbook")));
    await fixture.controller.importPackage();
    fixture.controller.navigate(index === 0 ? "visual_novel" : "courseware");
    fixture.controller.act(index === 0 ? { type: "advance" } : { type: "slide_step", direction: 1 });
    fixture.controller.act({ type: "settings", patch: { fontSize: index === 0 ? 20 : 18 } });
    fixture.controller.act({ type: "bookmark", label: `Saved bookmark ${index}` });
    fixture.controller.setQuestionDraft(`Unsaved working question ${index}`);
    confirmTaskScope(fixture);
    fixture.setRequestId(() => `00000000-0000-4000-8000-00000000000${index + 1}`);
    const task = await fixture.controller.prepareReadingTask();
    assert.ok(fixture.documentStorage(task.targetNamespace).files.size > 0);
    await fixture.controller.exportPackage();
  }
  assert.equal(resources.size, 2);
  assert.notEqual(first.controller.getSnapshot().lastExportPath, second.controller.getSnapshot().lastExportPath);
  const saved = fixtures.map(fixture => {
    const path = fixture.controller.getSnapshot().lastExportPath!;
    const bytes = resources.get(path)!;
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    assert.deepEqual(Object.keys(JSON.parse(text)).sort(), ["format", "package", "page", "session"]);
    assert.equal(text, serializeReadingFile(fixture.controller.getSnapshot()));
    assert.ok(!text.includes("Unsaved working question"));
    return { path, bytes: bytes.slice(), text, reading: parseReadingFile(text), task: fixture.controller.getSnapshot().taskOwner.entries[0]! };
  });
  for (const fixture of fixtures) {
    await fixture.handoff("instance_destroy");
    await fixture.controller.dispose();
    fixture.documentStorage(fixture.controller.getSnapshot().taskOwner.entries[0]!.targetNamespace).files.clear();
    fixture.storage.files.clear();
  }
  const opened = controllerFixture(undefined, "saved-reader-new");
  await opened.controller.initialize();
  assert.equal(opened.controller.getSnapshot().loaded, false);
  assert.equal(opened.controller.getSnapshot().questionDraft, "");
  assert.equal(opened.controller.getSnapshot().preparedSource, null);
  assert.deepEqual(opened.controller.getSnapshot().taskOwner.entries, []);
  for (const item of saved) {
    assert.deepEqual(resources.get(item.path), item.bytes);
    opened.setImport(item.text);
    await opened.controller.importPackage();
    const current = opened.controller.getSnapshot();
    assert.deepEqual({ package: current.package, session: current.session, page: current.page }, item.reading);
    assert.equal(current.session.bookmarks.length, 1);
    assert.equal(current.taskOwner.ownerInstanceId, "saved-reader-new");
    assert.deepEqual(current.taskOwner.entries, []);
    assert.equal(current.taskOwner.history, null);
    assert.equal(current.questions.length, 0);
    assert.equal(current.questionDraft, "");
  }
  const beforeInvalid = serializeReadingFile(opened.controller.getSnapshot());
  opened.setImport(JSON.stringify({ ...JSON.parse(saved[0]!.text), taskOwner: first.controller.getSnapshot().taskOwner }));
  await opened.controller.importPackage();
  assert.equal(serializeReadingFile(opened.controller.getSnapshot()), beforeInvalid);
  assert.deepEqual(opened.controller.getSnapshot().taskOwner.entries, []);
  assert.ok(opened.controller.getSnapshot().error);
  confirmTaskScope(opened);
  opened.setRequestId(() => "00000000-0000-4000-8000-000000000003");
  const newTask = await opened.controller.prepareReadingTask();
  assert.ok(saved.every(item => item.task.targetNamespace !== newTask.targetNamespace && item.task.requestRef !== newTask.requestRef));
  assert.equal(opened.controller.getSnapshot().taskOwner.entries.length, 1);
  assert.equal(opened.taskCalls() + first.taskCalls() + second.taskCalls(), 0);
  for (const item of saved) assert.deepEqual(resources.get(item.path), item.bytes);
  await opened.controller.dispose();
});

test("both reading surfaces describe automatic persistence as instance working state, not saved user files", async () => {
  const fixture = controllerFixture();
  await fixture.controller.initialize();
  const controller = fixture.controller;
  const previousReact = Object.getOwnPropertyDescriptor(globalThis, "React");
  Object.defineProperty(globalThis, "React", { configurable: true, writable: true, value: React });
  try {
    for (const [storageState, label] of [["saved", "实例现场已暂存"], ["pending", "实例现场待暂存"], ["failed", "实例暂存未确认"]] as const) {
      const state = { ...controller.getSnapshot(), storageState };
      const empty = renderToStaticMarkup(createElement(EmptyReadingWorkspace, { state, controller }));
      const reading = renderToStaticMarkup(createElement(ResearchReaderView, {
        ...state, availability: controller.aiAvailability(),
        onQuestionDraft: controller.setQuestionDraft, onQuestionOptions: controller.setQuestionOptions, onSelectQuestion: controller.selectQuestion,
        onAnswerPresentation: controller.openAnswerPresentation, onAnswerAction: controller.actOnAnswer, onTaskDraft: controller.setTaskDraft,
        onSelectEvidence: controller.selectEvidence, onPrepareSource: controller.prepareSource, onCancelSource: controller.cancelSource,
        onClearSource: controller.clearPreparedSource, onRetrySave: controller.retrySave, onNavigate: controller.navigate, onAction: controller.act,
        onImport: controller.importPackage, onExport: controller.exportPackage, onGenerate: controller.generate, onAsk: controller.ask, onDemo: controller.useDemo,
      }));
      for (const markup of [empty, reading]) {
        assert.ok(markup.includes(label));
        assert.ok(!markup.includes("已保存在本机"));
        assert.equal(markup.includes("重试现场暂存"), storageState === "failed");
      }
      assert.ok(reading.includes("导出阅读包与进度 JSON"));
    }
  } finally {
    if (previousReact) Object.defineProperty(globalThis, "React", previousReact);
    else Reflect.deleteProperty(globalThis, "React");
    await controller.dispose();
  }
});
