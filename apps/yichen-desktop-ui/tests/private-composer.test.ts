import assert from "node:assert/strict";
import test from "node:test";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { PrivateComposer, PrivateComposerRecordTooLarge, settlePrivateComposerWrites, type PrivateComposerPort } from "../src/modules/conversation/private-composer.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

function fixture() {
  const rows = new Map<string, {revision: string; record: string | null}>();
  let login = "a".repeat(64), seq = 0;
  const port = (slot: string): PrivateComposerPort => ({
    async read() { return { login, ...(rows.get(slot) ?? { revision: null, record: null }) }; },
    async replace(epoch, expected, record) {
      if (epoch !== login) throw new DesktopRuntimeError("desktop.private_composer_denied", "");
      if ((rows.get(slot)?.revision ?? null) !== expected) throw new DesktopRuntimeError("desktop.private_composer_conflict", "");
      const revision = (++seq).toString(16).padStart(32, "0");
      rows.set(slot, { revision, record });
      return { revision };
    },
  });
  return { port, rows, logout: () => { login = "b".repeat(64); } };
}
function edit(state: ReturnType<typeof createInteractiveSessionState>, text: string) {
  state.update(c => ({ ...c, text, revision: c.revision + 1 }));
}
test("restore a cold private text draft only in its original scope; clearing deletes only it", async () => {
  const {port, rows} = fixture();
  const source = createInteractiveSessionState(port("A/work/chat"));
  await source.openPrivate();
  source.update(c => ({...c, text:"unsent", revision:1}));
  await source.flush();
  for (const other of ["B/work/chat","A/other/chat","A/work/other"]) {
    const isolated = createInteractiveSessionState(port(other));
    await isolated.openPrivate();
    assert.equal(isolated.read().text, "");
  }
  const cold = createInteractiveSessionState(port("A/work/chat"));
  await cold.openPrivate();
  assert.equal(cold.read().text, "unsent");
  cold.update(c => ({...c, text:"", revision:2}));
  await cold.flush();
  assert.equal(rows.get("A/work/chat")?.record, null);
  assert.notEqual(rows.get("A/work/chat")?.revision, null);
});

test("an over-limit message draft is still recoverable; only a giant serialized record stays editable in memory", async () => {
  const f = fixture(), port = f.port("same");
  const state = createInteractiveSessionState(port);
  await state.openPrivate();
  const edit = (text: string) => state.update(c => ({ ...c, text, revision: c.revision + 1 }));
  const recoverable = "汉\u{1f4ac}".repeat(6000) + "\n末尾";
  edit(recoverable);
  await state.flush();
  const cold = createInteractiveSessionState(port);
  await cold.openPrivate();
  assert.equal(cold.read().text, recoverable);
  assert.equal(cold.read().privateDraftTooLarge, false);

  // JSON escapes each backslash, so the record exceeds the native cap before the text alone does.
  const limited = "\\".repeat(131_072) + "tail";
  const before = f.rows.get("same");
  edit(limited);
  await assert.rejects(state.flush(), PrivateComposerRecordTooLarge);
  assert.equal(state.read().text, limited);
  assert.equal(state.read().privateStatus, "ready", "size is not an authority or persistence failure");
  assert.equal(state.read().privateDraftTooLarge, true);
  assert.equal(f.rows.get("same"), before, "do not replace the last saved draft with a prefix or an empty value");

  edit("修改后仍可自动保存");
  assert.equal(state.read().privateDraftTooLarge, false);
  await state.flush();
  assert.equal((await new PrivateComposer(port).open())?.text, "修改后仍可自动保存");
});
test("a revoked read cannot publish; stale login or revision cannot clear a later edit", async () => {
  const f = fixture(), port = f.port("same");
  const draft = new PrivateComposer(port);
  const delayed = draft.open();
  draft.revoke();
  await assert.rejects(delayed);
  await assert.rejects(draft.save("stale",1,null));
  const other = new PrivateComposer(port);
  await draft.open();
  await draft.save("old",1,null);
  await other.open();
  await other.save("new",2,null);
  await assert.rejects(draft.save("",2,null));
  f.logout();
  await assert.rejects(other.save("",3,null));
  assert.equal((await new PrivateComposer(port).open())?.text, "new");
});
test("cold unknown is lookup-only and accepted operations leave no sent body behind", async () => {
  const f = fixture(), port = f.port("same");
  const writer = createInteractiveSessionState(port);
  await writer.openPrivate();
  const command = {action:"start", request:{project_id:"p",conversation_id:"c", request_id:"req", text:"sent", model_option_ref:"m"}} as const;
  writer.update(c => ({...c, text:"sent", revision:1, pending:{command, draftRevision:1,state:"submitting"}}));
  await writer.flush();
  writer.update(c => ({...c, text:"later edit", revision:2}));
  await writer.flush();
  const cold = createInteractiveSessionState(port);
  await cold.openPrivate();
  assert.equal(cold.read().pending?.state,"unknown");
  assert.equal(cold.read().pending?.command.request.request_id,"req");
  assert.equal(cold.read().text,"later edit");
  cold.update(c => ({...c,pending:{command, draftRevision:1,state:"accepted"}}));
  await cold.flush();
  assert.doesNotMatch(f.rows.get("same")!.record!, /"sent"|"req"/);
  assert.equal((await new PrivateComposer(port).open())?.text,"later edit");
});
test("normal exit waits for pending writes including a coalesced final edit", async () => {
  const f = fixture(), port = f.port("same");
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const draft = new PrivateComposer({ ...port, async replace(...args) { await gate; return port.replace(...args); } });
  await draft.open();
  const first = draft.save("one",1,null);
  const second = draft.save("two",2,null);
  const closing = settlePrivateComposerWrites();
  release();
  await closing;
  assert.equal((await new PrivateComposer(port).open())?.text, "two");
  await Promise.all([first,second]);
});
test("native permission or identity changes blank the editor without rewriting the stored draft", async () => {
  const f = fixture(), port = f.port("same");
  const initial = new PrivateComposer(port);
  await initial.open();
  await initial.save("original", 1, null);
  for (const code of ["desktop.private_composer_denied", "llm.workbench.identity_changed", "conversation.framework.native_identity_changed"]) {
    const state = createInteractiveSessionState({...port, async replace() { throw new DesktopRuntimeError(code, ""); } });
    await state.openPrivate();
    edit(state, "local edit");
    await assert.rejects(state.flush());
    assert.equal(state.read().text.length, 0);
    assert.equal(state.read().privateStatus, "denied");
    assert.equal(state.canEditDraft(), false);
  }
  assert.equal((await new PrivateComposer(port).open())?.text, "original");
});

test("a lost write receipt leaves the current draft editable until the same record is read back", async () => {
  const f = fixture(), port = f.port("same");
  let writes = 0, reads = 0;
  const state = createInteractiveSessionState({
    read() { reads++; return port.read(); },
    async replace(...args) {
      const reply = await port.replace(...args);
      if (++writes === 1) throw new Error("synthetic_lost_receipt");
      return reply;
    },
  });
  await state.openPrivate();
  edit(state, "synthetic\n\nsummary");
  await assert.rejects(state.flush());
  assert.equal(state.read().privateStatus, "unavailable");
  assert.equal(state.canEditDraft(), true);
  edit(state, "");
  assert.equal(state.read().text.length, 0);
  assert.equal(writes, 1);
  await state.recoverPrivate();
  assert.equal(state.read().privateStatus, "ready");
  assert.equal(f.rows.get("same")?.record, null);
  assert.deepEqual({ reads, writes }, { reads: 2, writes: 2 });
});

test("a read of the old empty slot must not let a delayed write resurrect text the user cleared", async () => {
  const f = fixture(), port = f.port("same");
  let finishOld!: () => ReturnType<PrivateComposerPort["replace"]>;
  let writes = 0;
  const state = createInteractiveSessionState({
    ...port,
    async replace(...args) {
      if (++writes === 1) {
        finishOld = () => port.replace(...args);
        throw new Error("synthetic_unknown_commit");
      }
      return port.replace(...args);
    },
  });
  await state.openPrivate();
  edit(state, "late");
  await assert.rejects(state.flush());
  edit(state, "");
  await state.recoverPrivate();
  assert.equal(state.read().privateStatus, "ready");
  assert.equal(writes, 2);
  await assert.rejects(finishOld(), (error: DesktopRuntimeError) => error.code === "desktop.private_composer_conflict");
  assert.equal((await port.read()).record, null);
});

test("an independent writer's newer draft is not cleared or overwritten during recovery", async () => {
  const f = fixture(), port = f.port("same");
  const state = createInteractiveSessionState(port);
  await state.openPrivate();
  const other = new PrivateComposer(port);
  await other.open();
  await other.save("independent writer", 1, null);
  const confirmed = f.rows.get("same");
  edit(state, "local");
  await assert.rejects(state.flush());
  assert.equal(state.read().privateStatus, "conflict");
  assert.equal(state.canEditDraft(), true);
  edit(state, "");
  await state.recoverPrivate();
  assert.equal(state.read().privateStatus, "conflict");
  assert.equal(state.read().text.length, 0);
  assert.equal(f.rows.get("same"), confirmed);
  await state.recoverPrivate(true);
  assert.equal(state.read().privateStatus, "ready");
  assert.equal(state.read().text, "independent writer");
  assert.equal(f.rows.get("same"), confirmed);
});

test("a read with a changed login stamp cannot publish or persist the previous login's edit", async () => {
  const f = fixture(), port = f.port("same");
  let writes = 0;
  const state = createInteractiveSessionState({
    ...port,
    async replace() { writes++; throw new DesktopRuntimeError("identity.commit_admission_busy", ""); },
  });
  await state.openPrivate();
  edit(state, "local");
  await assert.rejects(state.flush());
  f.logout();
  await state.recoverPrivate();
  assert.equal(state.read().privateStatus, "denied");
  assert.equal(state.canEditDraft(), false);
  assert.equal(state.read().text.length, 0);
  assert.equal(writes, 1);
  assert.equal(f.rows.size, 0);
});
