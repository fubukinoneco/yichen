import assert from "node:assert/strict";
import test from "node:test";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { PrivateComposer, PrivateComposerRecordTooLarge, settlePrivateComposerWrites, type PrivateComposerPort } from "../src/modules/conversation/private-composer.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

function fixture() {
  const rows = new Map<string, {revision: string; record: string}>();
  let login = "first", seq = 0;
  const port = (slot: string): PrivateComposerPort => ({
    async read() { return { login, ...(rows.get(slot) ?? { revision: null, record: null }) }; },
    async replace(epoch, expected, record) {
      if (epoch !== login || (rows.get(slot)?.revision ?? null) !== expected) throw new Error("denied");
      const revision = record === null ? null : String(++seq);
      if (record !== null && revision !== null) rows.set(slot, { revision, record });
      else rows.delete(slot);
      return { revision };
    },
  });
  return { port, rows, logout: () => { login = "second"; } };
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
  assert.equal(rows.size, 0);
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
  assert.doesNotMatch(f.rows.get("same")!.record, /"sent"|"req"/);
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
test("a native role rejection blanks the editor without rewriting the stored draft", async () => {
  const f = fixture(), port = f.port("same");
  const initial = new PrivateComposer(port);
  await initial.open();
  await initial.save("original", 1, null);
  const state = createInteractiveSessionState({...port, async replace() {
    throw new DesktopRuntimeError("desktop.private_composer_denied", "");
  }});
  await state.openPrivate();
  state.update(c => ({ ...c, text: "local edit", revision: 2 }));
  await assert.rejects(state.flush());
  assert.equal(state.read().text, "");
  assert.equal(state.read().privateStatus, "unavailable");
  assert.equal((await new PrivateComposer(port).open())?.text, "original");
});
