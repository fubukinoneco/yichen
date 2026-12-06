import assert from "node:assert/strict";
import test from "node:test";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  ConversationProgress,
  type ConversationProgressEntry,
} from "../src/modules/conversation/conversation-progress.js";

type Fixture = ConversationProgressEntry & Readonly<{ label: string }>;
const renderRow = (item: Fixture, disclosure: ReactNode) => <span>{item.label}{disclosure}</span>;

test("shared conversation progress omits empty groups and does not make a single entry collapsible", () => {
  assert.equal(renderToStaticMarkup(<ConversationProgress items={[]} renderRow={renderRow} />), "");
  const items: readonly Fixture[] = [{ id: "one", label: "First receipt", state: "running" }];
  assert.equal(
    renderToStaticMarkup(<ConversationProgress items={items} renderRow={renderRow} />),
    '<div class="ai-progress-block"><span>First receipt</span></div>',
  );
});

test("shared conversation progress keeps receipt order and defaults to expanded while running", () => {
  const terminal: readonly Fixture[] = [
    { id: "one", label: "First receipt", state: "completed" },
    { id: "two", label: "Second receipt", state: "failed" },
  ];
  const active: readonly Fixture[] = [
    ...terminal, { id: "three", label: "Third receipt", state: "running" },
  ];
  const closed = renderToStaticMarkup(<ConversationProgress items={terminal} renderRow={renderRow} />);
  const opened = renderToStaticMarkup(<ConversationProgress items={active} renderRow={renderRow} />);
  assert.match(closed, /^<details class="ai-progress-block">/u);
  assert.match(opened, /^<details class="ai-progress-block" open="">/u);
  assert.match(opened, /<summary><span>First receipt<svg[^>]*ai-progress-disclosure/u);
  assert.match(opened, /<ol><li><span>Second receipt<\/span><\/li><li><span>Third receipt<\/span><\/li><\/ol>/u);
});
