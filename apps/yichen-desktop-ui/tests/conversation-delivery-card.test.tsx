import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ConversationDeliveryCard } from "../src/ai/conversation-delivery-card.js";

test("an explicitly supplied directory is not inferred as an archive or a file preview", () => {
  const html = renderToStaticMarkup(<ConversationDeliveryCard
    displayName="release.zip" targetKind="directory" sizeBytes={12} mimeType="application/zip"
  />);
  assert.match(html, /^<div /u);
  assert.match(html, /data-file-kind="directory"/u);
  assert.match(html, /<small>\u6587\u4ef6\u5939<\/small>/u);
  assert.doesNotMatch(html, /12 B|<a |href=|<button /u);
});

test("an open action remains a button supplied by the caller, with file behavior unchanged", () => {
  const onOpen = () => { throw new Error("rendering must not open a target"); };
  const directory = renderToStaticMarkup(<ConversationDeliveryCard
    displayName="release" targetKind="directory" onOpen={onOpen} disabled
  />);
  assert.match(directory, /^<button type="button"/u);
  assert.match(directory, /aria-label="\u6253\u5f00\u6587\u4ef6\u5939\uff1arelease"/u);
  assert.match(directory, /disabled=""/u);
  assert.doesNotMatch(directory, /href=/u);

  const file = renderToStaticMarkup(<ConversationDeliveryCard displayName="release.zip" sizeBytes={12} onOpen={onOpen} />);
  assert.match(file, /data-file-kind="archive"/u);
  assert.match(file, /<small>ZIP \u00b7 12 B<\/small>/u);
  assert.match(file, /aria-label="\u67e5\u770brelease\.zip"/u);
});
