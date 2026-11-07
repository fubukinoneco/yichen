import assert from "node:assert/strict";
import test from "node:test";
import { controllerFixture, memoryFiles } from "./test-ports.js";
import { AI_UNAVAILABLE, parseReadingFile, serializeReaderState, serializeReadingFile, parseReaderState, safeStatusTitle } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import { createDemoPackage } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import { readPreparedSource } from "../../../../components/system/yichen.research_reader/frontend/source-reader.js";
import type { PreparedReadingTaskSource } from "../../../../components/system/yichen.research_reader/frontend/source-input.js";
import { requireStandardDocumentReaderTool } from "../../src/tools/standard-tools/document-reader.js";
import type { ComponentProjectionHandoffContext } from "../../src/components/component-authoring-api.js";

async function taskSource(text: string, handleId: string): Promise<PreparedReadingTaskSource> {
  const source = await readPreparedSource(requireStandardDocumentReaderTool(), "synthetic.txt", new TextEncoder().encode(text), { signal: new AbortController().signal, progress: () => {} });
  return { source, binding: { asset_id: source.source.id, handle: { handle_id: handleId, kind: "file", mime_type: "text/plain", display_name: "synthetic.txt",
    size_bytes: source.sourceBytes, sha256: source.fingerprint, expires_at_unix_ms: Date.now() + 3_600_000 } } };
}

test("a new instance is empty, imports only validated packages, and never calls AI", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  assert.equal(f.controller.getSnapshot().loaded, false);
  f.setImport(JSON.stringify(createDemoPackage("textbook"))); await f.controller.importPackage();
  assert.equal(f.controller.getSnapshot().loaded, true); assert.equal(f.controller.getSnapshot().storageState, "saved");
  const prior = f.controller.getSnapshot().package;
  f.setImport('{"meta":{"schemaVersion":"unsafe"}}'); await f.controller.importPackage();
  assert.equal(f.controller.getSnapshot().package, prior);
  await f.controller.ask("Why?"); await f.controller.generate(f.controller.getSnapshot().taskDraft);
  assert.equal(f.controller.getSnapshot().error, AI_UNAVAILABLE); assert.equal(f.taskCalls(), 0);
  await f.controller.dispose(); assert.equal(f.timers.size, 0);
});

test("handoff flushes cursor, settings and drafts; a fresh owner reopens the same user-data progress", async () => {
  const storage = memoryFiles(); const f = controllerFixture(storage); await f.controller.initialize();
  await f.controller.useDemo("academic");
  f.controller.navigate("visual_novel"); f.controller.act({ type: "advance" });
  f.controller.act({ type: "settings", patch: { fontSize: 20 } }); f.controller.setQuestionDraft("A retained question");
  await f.handoff("full_page_open");
  const expected = serializeReaderState(f.controller.getSnapshot());
  await f.controller.dispose();
  const next = controllerFixture(storage); await next.controller.initialize();
  assert.deepEqual(serializeReaderState(next.controller.getSnapshot()), expected);
  assert.equal(next.controller.getSnapshot().questionDraft, "A retained question");
  assert.equal(next.controller.getSnapshot().session.settings.fontSize, 20);
  assert.equal(next.controller.getSnapshot().storageState, "saved");
  await next.controller.dispose();
});

test("presentation switches preserve both cursors and explicit saved sessions reopen with the same positions", async () => {
  const f = controllerFixture(); await f.controller.initialize(); await f.controller.useDemo("academic");
  f.controller.act({ type: "slide", slideId: "slide3" });
  f.controller.act({ type: "slide_step", direction: 1 });
  f.controller.navigate("visual_novel"); f.controller.act({ type: "advance" });
  const expected = structuredClone(f.controller.getSnapshot().session);
  assert.equal(expected.sceneId, "decision"); assert.equal(expected.slideId, "slide3"); assert.equal(expected.slideStep, 1);
  for (const page of ["courseware", "visual_novel", "source", "courseware", "questions", "visual_novel"] as const) {
    f.controller.navigate(page);
    assert.deepEqual(f.controller.getSnapshot().session, expected, page);
  }
  assert.equal(f.controller.getSnapshot().questionOptions.presentation, "courseware");
  await f.controller.exportPackage();
  const saved = f.exported();
  assert.deepEqual(parseReadingFile(saved).session, expected);
  const reopened = controllerFixture(); await reopened.controller.initialize(); reopened.setImport(saved); await reopened.controller.importPackage();
  reopened.controller.navigate("courseware");
  assert.deepEqual(reopened.controller.getSnapshot().session, expected);
  assert.equal(f.taskCalls(), 0); assert.equal(reopened.taskCalls(), 0);
  await f.controller.dispose(); await reopened.controller.dispose();
});

test("failed persistence blocks handoff and preserves editable state until retry", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  f.setImport(JSON.stringify(createDemoPackage())); await f.controller.importPackage();
  f.controller.setQuestionDraft("Do not lose this");
  f.storage.beforeWrite(async path => { if (path.startsWith("head-")) throw new Error("disk.full"); });
  await assert.rejects(f.handoff("projection_close"), /disk.full/);
  assert.equal(f.controller.getSnapshot().storageState, "failed");
  f.controller.setQuestionDraft("Still editable");
  assert.equal(f.controller.getSnapshot().questionDraft, "Still editable");
  f.storage.beforeWrite(null); await f.controller.retrySave(); await f.handoff();
  assert.equal(f.controller.getSnapshot().dirty, false);
  await f.controller.dispose();
});

test("a newer projection's lease is not suspended by late cleanup of the old projection", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  const oldRelease = f.controller.resumeProjection(); f.controller.resumeProjection(); oldRelease();
  f.controller.setQuestionDraft("new owner"); assert.equal(f.controller.getSnapshot().questionDraft, "new owner");
  await f.controller.dispose();
});

test("continue handoffs restore the retained projection without replacing its lease and keep actions and import usable", async () => {
  const contexts: ComponentProjectionHandoffContext[] = [
    { reason: "full_page_open", resourceDisposition: "transfer", executionDisposition: "continue" },
    { reason: "full_page_close", resourceDisposition: "transfer", executionDisposition: "continue" },
    { reason: "style_change", resourceDisposition: "transfer", executionDisposition: "continue" },
    { reason: "projection_minimize", resourceDisposition: "retain_instance", executionDisposition: "continue" },
  ];
  for (const context of contexts) {
    const f = controllerFixture(); await f.controller.initialize();
    const release = f.controller.resumeProjection();
    try {
      await f.controller.useDemo("textbook"); f.controller.navigate("visual_novel"); f.controller.act({ type: "advance" });
      assert.equal(f.controller.getSnapshot().session.sceneId, "decision");
      await f.handoff(context);
      assert.equal(f.controller.isProjectionActive(), true, context.reason);
      f.controller.act({ type: "choose", choiceId: "choice_example" });
      assert.equal(f.controller.getSnapshot().session.sceneId, "branch_example", context.reason);
      await f.controller.importPackage();
      assert.equal(f.packageOpenCalls(), 1, context.reason);
      assert.equal(f.controller.getSnapshot().busy, false); assert.equal(f.controller.getSnapshot().error, null);
      release();
      assert.equal(f.controller.isProjectionActive(), false, "the original projection lease still owns cleanup");
    } finally { await f.controller.dispose(); }
  }
});

test("pause, suspend, release and an already paused continue handoff reject interaction until the original resume path", async () => {
  const contexts: ComponentProjectionHandoffContext[] = [
    { reason: "desktop_switch", resourceDisposition: "retain_instance", executionDisposition: "pause" },
    { reason: "projection_close", resourceDisposition: "retain_instance", executionDisposition: "suspend" },
    { reason: "instance_freeze", resourceDisposition: "retain_instance", executionDisposition: "suspend" },
    { reason: "instance_destroy", resourceDisposition: "release", executionDisposition: "continue" },
    { reason: "full_page_open", resourceDisposition: "transfer", executionDisposition: "continue" },
  ];
  for (const context of contexts) {
    const f = controllerFixture(); await f.controller.initialize(); f.controller.resumeProjection();
    try {
      await f.controller.useDemo("textbook"); f.controller.navigate("visual_novel"); f.controller.act({ type: "advance" });
      if (context.reason === "full_page_open") f.controller.pauseProjection();
      await f.handoff(context);
      assert.equal(f.controller.isProjectionActive(), false, context.reason);
      f.controller.act({ type: "choose", choiceId: "choice_example" }); await f.controller.importPackage();
      assert.equal(f.controller.getSnapshot().session.sceneId, "decision"); assert.equal(f.packageOpenCalls(), 0);
      f.controller.resumeProjection();
      f.controller.act({ type: "choose", choiceId: "choice_example" }); await f.controller.importPackage();
      assert.equal(f.controller.getSnapshot().session.sceneId, "branch_example"); assert.equal(f.packageOpenCalls(), 1);
    } finally { await f.controller.dispose(); }
  }
});

test("late handoff success or failure cannot override a newer projection, pause, cleanup or disposal", async () => {
  for (const outcome of ["success", "failure"] as const) for (const lifecycle of ["new_projection", "pause", "cleanup", "dispose"] as const) {
    const f = controllerFixture(); await f.controller.initialize(); const release = f.controller.resumeProjection();
    await f.controller.useDemo("textbook");
    if (lifecycle === "new_projection") f.controller.pauseProjection();
    let entered!: () => void, finish!: () => void;
    const flushing = new Promise<void>(done => { entered = done; });
    const gate = new Promise<void>(done => { finish = done; });
    f.beforeContentPublish(async () => { entered(); await gate; if (outcome === "failure") throw new Error("test.handoff.late_failure"); });
    const handoff = f.handoff().then(() => null, (cause: unknown) => cause);
    try {
      await flushing;
      assert.equal(f.controller.isProjectionActive(), false, "the flush temporarily blocks interaction");
      await f.controller.importPackage(); assert.equal(f.packageOpenCalls(), 0);
      if (lifecycle === "new_projection") f.controller.resumeProjection();
      else if (lifecycle === "pause") f.controller.pauseProjection();
      else if (lifecycle === "cleanup") release();
      else await f.controller.dispose();
      finish();
      const error = await handoff;
      if (outcome === "failure") assert.match(String(error), /test.handoff.late_failure/u);
      else assert.equal(error, null);
      assert.equal(f.controller.isProjectionActive(), lifecycle === "new_projection", `${lifecycle}/${outcome}`);
      assert.equal(f.controller.getSnapshot().error, null, "an obsolete handoff must not replace the current projection's error state");
    } finally { finish(); await handoff; await f.controller.dispose(); }
  }
});

test("edits accepted during a pending save are included in the subsequent handoff commit", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  let entered!: () => void, release!: () => void;
  const writing = new Promise<void>(done => { entered = done; });
  const gate = new Promise<void>(done => { release = done; });
  let held = false;
  f.storage.beforeWrite(async path => { if (path.startsWith("head-") && !held) { held = true; entered(); await gate; } });
  f.controller.setQuestionDraft("first"); const first = f.controller.retrySave(); await writing;
  f.controller.setQuestionDraft("newer draft"); const handoff = f.handoff(); release();
  await first; await handoff;
  const expected = serializeReaderState(f.controller.getSnapshot()); await f.controller.dispose();
  const next = controllerFixture(f.storage); await next.controller.initialize();
  assert.deepEqual(serializeReaderState(next.controller.getSnapshot()), expected);
  assert.equal(next.controller.getSnapshot().questionDraft, "newer draft"); await next.controller.dispose();
});

test("saved state and session exports reject future formats and retain exact valid session", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  f.setImport(JSON.stringify(createDemoPackage())); await f.controller.importPackage();
  const state = f.controller.getSnapshot();
  assert.deepEqual(parseReadingFile(serializeReadingFile(state)).session, state.session);
  const parsed = JSON.parse(new TextDecoder().decode(serializeReaderState(state))); parsed.version = 99;
  assert.throws(() => parseReaderState(new TextEncoder().encode(JSON.stringify(parsed)), state), /invalid_state/);
  assert.equal(safeStatusTitle("C:\\private\\paper.pdf"), "研读剧场");
  assert.ok(new TextEncoder().encode(safeStatusTitle("证据".repeat(200))).byteLength <= 256);
  await f.controller.dispose();
});

test("unpublished prototype state versions are rejected without clearing their nonempty bytes", async () => {
  for (const version of [1, 2]) {
    const f = controllerFixture(), pkg = createDemoPackage();
    const current = JSON.parse(new TextDecoder().decode(serializeReaderState({ ...f.controller.getSnapshot(), loaded: true, package: pkg, questionDraft: "Nonempty retained bytes" })));
    current.version = version;
    const bytes = new TextEncoder().encode(JSON.stringify(current)); await f.host.store.save(0, bytes);
    const writes = f.storage.writes.length;
    await assert.rejects(f.controller.initialize(), /invalid_state/);
    assert.equal(f.storage.writes.length, writes); assert.deepEqual((await f.host.store.load()).bytes, bytes);
    await f.controller.dispose();
  }
});

test("future or malformed stored leaves reject without overwriting the archive", async () => {
  for (const change of ["future", "unknown-field", "bad-profile", "unknown-block"] as const) {
    const f = controllerFixture();
    const current = JSON.parse(new TextDecoder().decode(serializeReaderState(f.controller.getSnapshot())));
    if (change === "future") current.version = 99;
    if (change === "unknown-block") current.taskDraft.scope.detailBlockIds = ["all"];
    if (change === "unknown-field") current.taskDraft.unknown = true;
    if (change === "bad-profile") current.taskDraft.level = 7;
    const bytes = new TextEncoder().encode(JSON.stringify(current)); await f.host.store.save(0, bytes);
    const writes = f.storage.writes.length;
    await assert.rejects(f.controller.initialize(), /invalid_/);
    assert.equal(f.storage.writes.length, writes); assert.deepEqual((await f.host.store.load()).bytes, bytes);
    await f.controller.dispose();
  }
});

test("source input leases are paired with their preview, not serialized, and require new preparation after reopen", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  const first = await taskSource("First source.", "wai-v1-ephemeral-first"); f.setSourcePreparation(async () => first); await f.controller.prepareSource();
  assert.equal(f.controller.getSnapshot().preparedSourceBinding?.handle.handle_id, first.binding.handle.handle_id);
  const saved = serializeReaderState(f.controller.getSnapshot());
  assert.ok(!new TextDecoder().decode(saved).includes("wai-v1-ephemeral-first"));
  assert.equal(parseReaderState(saved, f.controller.getSnapshot()).preparedSourceBinding, null);
  await f.controller.dispose();
  const reopened = controllerFixture(f.storage); await reopened.controller.initialize();
  assert.equal(reopened.controller.getSnapshot().preparedSource?.fingerprint, first.source.fingerprint);
  assert.equal(reopened.controller.getSnapshot().preparedSourceBinding, null);
  const next = await taskSource("A new source.", "wai-v1-ephemeral-next"); reopened.setSourcePreparation(async () => next); await reopened.controller.prepareSource();
  assert.equal(reopened.controller.getSnapshot().preparedSource?.fingerprint, next.source.fingerprint);
  assert.equal(reopened.controller.getSnapshot().preparedSourceBinding?.handle.handle_id, next.binding.handle.handle_id);
  reopened.controller.clearPreparedSource();
  assert.equal(reopened.controller.getSnapshot().preparedSource, null); assert.equal(reopened.controller.getSnapshot().preparedSourceBinding, null);
  assert.equal(reopened.taskCalls(), 0); await reopened.controller.dispose();
});

test("concurrent source preparation does not duplicate picker work and cancellation preserves the previous source and binding", async () => {
  const f = controllerFixture(); await f.controller.initialize();
  const original = await taskSource("Original source.", "wai-v1-original"); f.setSourcePreparation(async () => original); await f.controller.prepareSource();
  const candidate = await taskSource("Newly selected source.", "wai-v1-cancelled");
  let release!: () => void, calls = 0;
  const pending = new Promise<void>(done => { release = done; });
  f.setSourcePreparation(async control => { calls++; await pending; assert.equal(control.signal.aborted, true); return candidate; });
  const first = f.controller.prepareSource(); await f.controller.prepareSource(); f.controller.cancelSource(); release(); await first;
  assert.equal(calls, 1);
  assert.equal(f.controller.getSnapshot().preparedSource?.fingerprint, original.source.fingerprint);
  assert.equal(f.controller.getSnapshot().preparedSourceBinding?.handle.handle_id, original.binding.handle.handle_id);
  assert.equal(f.taskCalls(), 0); await f.controller.dispose();
});

test("explicit export reports only a confirmed resource destination and leaves the draft store and reading cursor unchanged", async () => {
  const f = controllerFixture(); await f.controller.initialize(); await f.controller.useDemo("academic");
  const snapshot = serializeReaderState(f.controller.getSnapshot()); const writes = f.storage.writes.length;
  await f.controller.exportPackage();
  assert.match(f.controller.getSnapshot().lastExportPath ?? "", /^resource-data\//u);
  assert.deepEqual(serializeReaderState(f.controller.getSnapshot()), snapshot); assert.equal(f.storage.writes.length, writes);
  assert.equal(parseReadingFile(f.exported()).package.meta.id, f.controller.getSnapshot().package.meta.id);
  const prior = f.controller.getSnapshot().lastExportPath;
  f.setSaveError(new Error("file_picker.resource_save_effect_uncertain")); await f.controller.exportPackage();
  assert.equal(f.controller.getSnapshot().lastExportPath, prior); assert.ok(f.controller.getSnapshot().error);
  assert.deepEqual(serializeReaderState(f.controller.getSnapshot()), snapshot); assert.equal(f.taskCalls(), 0);
  await f.controller.dispose();
});
