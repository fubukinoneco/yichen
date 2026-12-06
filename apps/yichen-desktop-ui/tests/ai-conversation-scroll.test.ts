import assert from "node:assert/strict";
import test from "node:test";
import { conversationScrollTarget } from "../src/ai/ai-conversation-scroll.js";

const base = {
  scrollTop: 400,
  scrollHeight: 800,
  messageCount: 2,
  firstMessageId: "first",
  contextChanged: false,
  followingBottom: true,
  historyLoading: false,
  anchor: null,
};

test("body growth and older-message growth follow current content height when already at bottom", () => {
  assert.equal(
    conversationScrollTarget({ ...base, scrollHeight: 960 }).scrollTop,
    960,
  );
  assert.equal(
    conversationScrollTarget({ ...base, scrollHeight: 1200 }).scrollTop,
    1200,
  );
});

test("height changes never pull a reader back down after scrolling up", () => {
  assert.equal(
    conversationScrollTarget({
      ...base,
      followingBottom: false,
      scrollHeight: 960,
    }).scrollTop,
    null,
  );
});

test("prepend preserves its original message anchor while unrelated append does not consume it", () => {
  const anchor = {
    firstMessageId: "first",
    messageCount: 2,
    scrollTop: 120,
    scrollHeight: 800,
  };
  const appended = conversationScrollTarget({
    ...base,
    messageCount: 3,
    historyLoading: true,
    anchor,
  });
  assert.equal(appended.scrollTop, null);
  assert.equal(appended.clearAnchor, false);
  const prepended = conversationScrollTarget({
    ...base,
    firstMessageId: "older",
    messageCount: 5,
    scrollHeight: 1100,
    anchor,
    anchorOffsetDelta: 160,
  });
  assert.equal(prepended.scrollTop, 560);
  assert.equal(prepended.followingBottom, false);
  assert.equal(prepended.clearAnchor, true);
});

test("failed or duplicate old-page loads release the anchor without moving the reader", () => {
  const target = conversationScrollTarget({
    ...base,
    anchor: { ...base },
    followingBottom: false,
  });
  assert.equal(target.scrollTop, null);
  assert.equal(target.clearAnchor, true);
});

test("changing conversation context discards an old anchor and reveals the new conversation end", () => {
  const target = conversationScrollTarget({
    ...base,
    contextChanged: true,
    anchor: { ...base },
  });
  assert.equal(target.scrollTop, 800);
  assert.equal(target.clearAnchor, true);
});
