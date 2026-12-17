import assert from "node:assert/strict";
import test from "node:test";

import type { InteractiveSession } from "../src/platform/interactive-conversation-runtime.js";
import { createInteractiveDesignRuntime, type DesignEntry, type DesignFileInfo } from "../src/platform/interactive-design-runtime.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2), owner_epoch: 3 };
const session: InteractiveSession = {
  project_id: scope.project_id, owner_epoch: scope.owner_epoch, logical_project: true, permission_mode: "custom",
  session: { authority: "workbench", conversation_id: scope.conversation_id, source_workspace_id: id(100) },
  target: { kind: "workbench" }, title: "Reading guide", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 2,
  capabilities: { send: true, rename: true, close: true },
};
const empty: DesignEntry = { session, active_file_id: null, files: [] };
const docx: DesignFileInfo = {
  file_id: id(3), title: "Guide", format: "docx", revision: 4, page_count: 2, updated_at_ms: 60,
};
const pptx: DesignFileInfo = {
  file_id: id(4), title: "Slides", format: "pptx", revision: 1, page_count: 1, updated_at_ms: 61,
};
const entry: DesignEntry = { session, active_file_id: docx.file_id, files: [docx, pptx] };
const guide = { ...docx, pages: [{ title: "", body: "**Opening**" }, { title: "Closing", body: "" }] };
const slides = { ...pptx, pages: [{ title: "First slide", body: "Summary" }] };
const full = { entry, file: guide, unchanged: false };
const conditional = { entry, file: null, unchanged: true };
const noFile = { entry: empty, file: null, unchanged: false };
const unconfirmed = { code: "conversation.framework.design_response_unconfirmed" };
const invalid = { code: "conversation.framework.request_invalid" };
const sibling: InteractiveSession = { ...session, title: "Revision notes", owner_epoch: 7,
  session: { ...session.session, conversation_id: id(7) } };

test("private design IPC carries only the exact command payload and preserves unrelated drafts", async () => {
  const calls: unknown[] = [];
  const cursor = id(80);
  const first = { entries: [entry], next_cursor: cursor };
  const second = { entries: [], next_cursor: null };
  const selected = { entry: { ...entry, active_file_id: pptx.file_id }, file: slides, unchanged: false };
  const replies = [first, second, { entry: empty }, noFile, full, conditional, selected];
  const runtime = createInteractiveDesignRuntime(async (native, protocol, payload) => {
    calls.push([native, protocol, payload]);
    return replies.shift();
  });

  assert.deepEqual(await runtime.list(), first);
  assert.deepEqual(await runtime.list(cursor), second);
  assert.deepEqual(await runtime.create("  Reading guide  ", id(9)), empty);
  assert.deepEqual(await runtime.view(session), noFile);
  assert.deepEqual(await runtime.view(session, pptx), full, "an unchanged revision of the wrong file is not a cache hit");
  assert.deepEqual(await runtime.view(session, docx), conditional);
  assert.deepEqual(await runtime.select(session, pptx.file_id), selected);
  assert.deepEqual(calls, [
    ["conversation_framework_design_list", "conversation.framework.design.list", {}],
    ["conversation_framework_design_list", "conversation.framework.design.list", { cursor }],
    ["conversation_framework_design_create", "conversation.framework.design.create", { title: "Reading guide", mutation_id: id(9) }],
    ["conversation_framework_design_view", "conversation.framework.design.view", scope],
    ["conversation_framework_design_view", "conversation.framework.design.view", { ...scope, known_file_id: pptx.file_id, known_revision: pptx.revision }],
    ["conversation_framework_design_view", "conversation.framework.design.view", { ...scope, known_file_id: docx.file_id, known_revision: docx.revision }],
    ["conversation_framework_design_select", "conversation.framework.design.select", { ...scope, file_id: pptx.file_id }],
  ]);
});

test("a design response cannot substitute another owner epoch, project, conversation, or workspace", async () => {
  for (const different of [
    { ...session, owner_epoch: scope.owner_epoch + 1 },
    { ...session, project_id: id(50) },
    { ...session, session: { ...session.session, conversation_id: id(50) } },
    { ...session, session: { ...session.session, source_workspace_id: id(50) } },
    { ...session, logical_project: false },
    { ...session, state: "closed" },
  ]) {
    const runtime = createInteractiveDesignRuntime(async () => ({ ...full, entry: { ...entry, session: different } }));
    await assert.rejects(runtime.view(session), unconfirmed);
    await assert.rejects(runtime.select(session, docx.file_id), unconfirmed);
  }
});

test("the design adapter rejects conflicting document evidence and conditional reads", async () => {
  for (const value of [
    { ...full, entry: { ...entry, active_file_id: id(50) } },
    { ...full, entry: { ...entry, files: [docx, docx] } },
    { ...full, file: { ...guide, revision: docx.revision + 1 } },
    { ...full, file: { ...guide, pages: [guide.pages[0]] } },
    { ...full, file: { ...guide, pages: [{ title: "", body: " " }, guide.pages[1]] } },
    { ...conditional, file: guide },
    { ...noFile, unchanged: true },
  ]) {
    const runtime = createInteractiveDesignRuntime(async () => value);
    await assert.rejects(runtime.view(session, docx), unconfirmed);
  }
  const cached = createInteractiveDesignRuntime(async () => conditional);
  await assert.rejects(cached.view(session), unconfirmed);
  await assert.rejects(cached.view(session, pptx), unconfirmed);
  await assert.rejects(cached.view(session, { ...docx, revision: docx.revision - 1 }), unconfirmed);
  await assert.rejects(cached.select(session, docx.file_id), unconfirmed);
  const wrongSelected = createInteractiveDesignRuntime(async () => full);
  await assert.rejects(wrongSelected.select(session, pptx.file_id), unconfirmed);
});

test("pagination rejects a self cursor and duplicate design rows", async () => {
  const cursor = id(80);
  const loop = createInteractiveDesignRuntime(async () => ({ entries: [entry], next_cursor: cursor }));
  await assert.rejects(loop.list(cursor), unconfirmed);
  const duplicate = createInteractiveDesignRuntime(async () => ({ entries: [entry, entry], next_cursor: null }));
  await assert.rejects(duplicate.list(), unconfirmed);
});

test("invalid inputs stop before IPC, and ambiguous creates are not silently retried", async () => {
  const unknown = new Error("first create outcome unknown");
  let sent = 0;
  const runtime = createInteractiveDesignRuntime(async () => { sent += 1; throw unknown; });
  await assert.rejects(runtime.create(" ", id(9)), invalid);
  await assert.rejects(runtime.create("Reading guide", "mut-id"), invalid);
  await assert.rejects(runtime.list("bad-cursor"), invalid);
  await assert.rejects(runtime.view({ ...session, logical_project: false }), invalid);
  await assert.rejects(runtime.view(session, { ...docx, revision: 0 }), invalid);
  await assert.rejects(runtime.select(session, "unverified-file"), invalid);
  assert.equal(sent, 0);
  await assert.rejects(runtime.create("Reading guide", id(9)), unknown);
  assert.equal(sent, 1);
});

test("design conversations use their own exact scopes without changing the document anchor", async () => {
  const calls: unknown[] = [];
  const roster = [session, sibling];
  const runtime = createInteractiveDesignRuntime(async (native, protocol, payload) => {
    calls.push([native, protocol, payload]);
    switch (native) {
      case "conversation_framework_design_sessions_list": return { sessions: roster };
      case "conversation_framework_design_sessions_create": return { session: sibling };
      case "conversation_framework_design_session": return sibling;
      case "conversation_framework_design_view": return full;
      default: throw new Error(`unexpected command: ${native}`);
    }
  });
  assert.deepEqual(await runtime.listConversations(session), roster);
  assert.deepEqual(await runtime.createConversation(session, " Revision notes ", id(12)), sibling);
  assert.deepEqual(await runtime.openConversation(session, sibling), sibling);
  assert.deepEqual(await runtime.view(session), full);
  assert.deepEqual(calls, [
    ["conversation_framework_design_sessions_list", "conversation.framework.design.sessions.list", scope],
    ["conversation_framework_design_sessions_create", "conversation.framework.design.sessions.create",
      { ...scope, title: "Revision notes", mutation_id: id(12) }],
    ["conversation_framework_design_session", "conversation.framework.design.session",
      { project_id: scope.project_id, conversation_id: sibling.session.conversation_id, owner_epoch: sibling.owner_epoch }],
    ["conversation_framework_design_view", "conversation.framework.design.view", scope],
  ]);
});

test("private design conversation reads deny substituted anchors, sources, epochs, and duplicate rows", async () => {
  const foreign: InteractiveSession = { ...sibling, session: { ...sibling.session, source_workspace_id: id(40) } };
  for (const sessions of [[], [sibling, session], [session, sibling, sibling], [session, foreign],
    [session, { ...sibling, logical_project: false }], [session, { ...sibling, state: "closed" }],
    [session, { ...sibling, project_id: id(11) }], [{ ...session, owner_epoch: 4 }, sibling]]) {
    const runtime = createInteractiveDesignRuntime(async () => ({ sessions }));
    await assert.rejects(runtime.listConversations(session), unconfirmed);
  }
  let invoked = 0;
  const runtime = createInteractiveDesignRuntime(async () => { invoked++; return { ...sibling, owner_epoch: sibling.owner_epoch + 1 }; });
  await assert.rejects(runtime.openConversation(session, foreign), invalid);
  assert.equal(invoked, 0);
  await assert.rejects(runtime.openConversation(session, sibling), unconfirmed);
  assert.equal(invoked, 1);
  const wrongCreation = createInteractiveDesignRuntime(async () => ({ session: foreign }));
  await assert.rejects(wrongCreation.createConversation(session, sibling.title, id(12)), unconfirmed);
});
