import assert from "node:assert/strict";
import test from "node:test";

import { createPlainTextEditorBuffer } from "../src/tools/text-editor/plain-text-buffer.js";

test("plain text buffer is a headless editor capability with stable snapshots", () => {
  const buffer = createPlainTextEditorBuffer({
    editorId: "music-note",
    initialText: "first",
    maxContentBytes: 1_024,
  });
  const initial = buffer.getSnapshot();
  assert.deepEqual(initial.content, {
    format: "plain_text",
    text: "first",
    rich_document: null,
  });
  assert.equal(initial.dirty, false);
  assert.equal(initial.revision, 0);

  const changed = buffer.replaceText("second");
  assert.equal(changed.content.text, "second");
  assert.equal(changed.dirty, true);
  assert.equal(changed.revision, 1);
  assert.equal(buffer.replaceText("second"), changed);

  const restored = buffer.replaceText("first");
  assert.equal(restored.dirty, false);
  assert.equal(restored.revision, 2);
});

test("plain text buffer rejects unsafe or oversized content without mutation", () => {
  const buffer = createPlainTextEditorBuffer({
    editorId: "bounded-note",
    initialText: "safe",
    maxContentBytes: 96,
  });
  const before = buffer.getSnapshot();

  assert.throws(
    () => buffer.replaceText("unsafe\0text"),
    /content does not match/u,
  );
  assert.throws(
    () => buffer.replaceText("x".repeat(200)),
    /exceeds configured byte limit/u,
  );
  assert.equal(buffer.getSnapshot(), before);
});

test("plain text buffer rejects non-finite and fractional limits", () => {
  for (const maxContentBytes of [Number.NaN, Number.POSITIVE_INFINITY, 96.5]) {
    assert.throws(
      () =>
        createPlainTextEditorBuffer({
          editorId: "invalid-limit",
          maxContentBytes,
        }),
      /invalid text editor configuration/u,
    );
  }
});

test("source history restores exact entry identity and selection with monotonic revisions",()=>{
  const buffer=createPlainTextEditorBuffer({editorId:"source-history",initialText:"same",maxContentBytes:1024});
  buffer.setSelection({start:1,end:3,direction:"backward"});
  const initial=buffer.getSnapshot();
  const changed=buffer.replaceText("other",{start:5,end:5});
  const repeated=buffer.replaceText("same",{start:4,end:4});
  assert.notEqual(initial.historyEntryId,repeated.historyEntryId);
  assert.equal(buffer.undo().historyEntryId,changed.historyEntryId);
  const restored=buffer.undo();
  assert.equal(restored.historyEntryId,initial.historyEntryId);
  assert.equal(restored.content.text,"same");
  assert.ok(restored.revision>repeated.revision);
  assert.deepEqual(buffer.getSelection(),{start:1,end:3,direction:"backward"});
  assert.equal(buffer.redo().historyEntryId,changed.historyEntryId);
  assert.ok(buffer.getHistoryEntryIds().includes(repeated.historyEntryId));
});

test("source readonly and invalid selection reject before modifying history",()=>{
  const buffer=createPlainTextEditorBuffer({editorId:"source-readonly",initialText:"safe",maxContentBytes:1024});
  const before=buffer.getSnapshot();
  assert.throws(()=>buffer.replaceText("changed",{start:0,end:99}),/selection is out of range/);
  assert.equal(buffer.getSnapshot(),before);
  assert.equal(buffer.canUndo(),false);
  buffer.replaceText("changed");buffer.setReadOnly(true);
  const locked=buffer.getSnapshot();
  for(const operation of [()=>buffer.replaceText("no"),buffer.undo,buffer.redo])assert.throws(operation,/read_only/);
  buffer.setSelection({start:1,end:2});
  assert.equal(buffer.getSnapshot(),locked);
  buffer.setReadOnly(false);assert.equal(buffer.undo().content.text,"safe");
});

test("IME input is one history step and its wait resolves only after composition",async()=>{
  const buffer=createPlainTextEditorBuffer({editorId:"source-composition",initialText:"before",maxContentBytes:1024});
  buffer.setComposing(true);let ended=false;
  const wait=buffer.waitForComposition().then(()=>{ended=true;});
  buffer.replaceText("composition-a");buffer.replaceText("composition-b");
  await Promise.resolve();assert.equal(ended,false);
  assert.throws(buffer.undo,/composition_in_progress/);
  buffer.setComposing(false);await wait;
  assert.equal(ended,true);assert.equal(buffer.undo().content.text,"before");
  assert.equal(buffer.canUndo(),false);assert.equal(buffer.redo().content.text,"composition-b");
});

test("scroll and selection are view state, not document revisions",()=>{
  const buffer=createPlainTextEditorBuffer({editorId:"source-view",initialText:"source",maxContentBytes:1024});
  const before=buffer.getSnapshot();let publications=0;
  const unsubscribe=buffer.subscribe(()=>{publications++;});
  buffer.setScrollPosition({top:120,left:8});buffer.setSelection({start:2,end:4});
  assert.equal(buffer.getSnapshot(),before);assert.equal(publications,0);
  assert.deepEqual(buffer.getScrollPosition(),{top:120,left:8});
  buffer.replaceText("changed");assert.equal(publications,1);unsubscribe();
  buffer.replaceText("again");assert.equal(publications,1);
});
