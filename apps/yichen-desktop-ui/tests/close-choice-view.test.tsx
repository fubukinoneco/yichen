import assert from "node:assert/strict";
import test from "node:test";

import { renderToStaticMarkup } from "react-dom/server";

import { CloseChoiceLayer } from "../src/ui/close-choice-layer.js";

test("window close choice exposes background, exit, and remember controls", () => {
  const html = renderToStaticMarkup(
    <CloseChoiceLayer
      busy={false}
      error={null}
      onCancel={() => {}}
      onDecide={async () => {}}
    />,
  );

  assert.match(html, /关闭到后台/);
  assert.match(html, /直接退出程序/);
  assert.match(html, /记住这次选择，下次不再询问/);
  assert.match(html, /type="checkbox"/);
});
