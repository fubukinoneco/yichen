import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import { StandardGuidanceContent, StandardGuidanceView } from "../src/components/guidance/standard-guidance-view.js";
import { StandardGuidanceHelpButton } from "../src/components/guidance/standard-guidance-help-button.js";
import type { StandardGuidanceReading, StandardGuidanceRuntimePort } from "../src/platform/standard-guidance-runtime.js";

const reading: StandardGuidanceReading = {
  guide_id: "yichen.framework.operating_guide", guide_name: "Framework guide", version: "2.0.0", definition_hash: "a".repeat(64),
  requested_locator: "yichen.framework.operating_guide", locator_kind: "root", requested_purpose: "pixel_character", purpose: "pixel_character",
  resolution: "known_purpose", included_nodes: ["pixel_common", "pixel_character", "pixel_room"],
  content: "# Complete character guide\n\nC-P04\n\nC-PC06 final paragraph\n<script>not executable</script>", complete: true, read_only: true,
};
const port: StandardGuidanceRuntimePort = { catalog: async () => { throw new Error("unused during SSR"); }, read: async () => reading };

test("read surface renders real whole text and final paragraphs rather than a JSON node dump", () => {
  const html = renderToStaticMarkup(<StandardGuidanceContent reading={reading} />);
  assert.ok(html.includes("C-P04") && html.includes("C-PC06 final paragraph"));
  assert.ok(html.includes("&lt;script&gt;") && !html.includes("<script>"));
  assert.ok(!html.includes("definition_hash") && !html.includes("included_nodes"));
});

test("contextual help has an actual icon command and does not create a second canvas or unconditional reader call", () => {
  const html = renderToStaticMarkup(<StandardGuidanceHelpButton guideId={reading.guide_id} purpose="pixel_character" title="Character guide" className="pixel-tools-icon-button" port={port} />);
  assert.ok(html.includes('aria-label="Character guide"') && html.includes("<svg"));
  assert.ok(!html.includes("<dialog") && !html.includes("canvas"));
  const loading = renderToStaticMarkup(<StandardGuidanceView guideId={reading.guide_id} purpose="pixel_character" port={port} />);
  assert.ok(loading.includes('aria-label="指南阅读块"') && loading.includes('aria-busy="true"'));
});
