import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

test("short-host page catalogs scroll their controls and bounded current page together without shrinking the list", () => {
  const css = readFileSync(resolve(process.cwd(), "apps/yichen-desktop-ui/src/modules/multimedia/ui/app.css"), "utf8");
  const shortHost = css.match(/@container multimedia \(max-height: 570px\) \{([\s\S]*?)\n\}/u)?.[1];
  assert.ok(shortHost, "the fallback must respond to the multimedia host height, including narrow hosts");
  const page = shortHost.match(/\.mm-app\.mm-mode-page \.mm-browser-page\s*\{([^}]+)\}/u)?.[1];
  const list = shortHost.match(/\.mm-app\.mm-mode-page \.mm-browser-list\s*\{([^}]+)\}/u)?.[1];
  assert.ok(page); assert.ok(list);
  assert.match(page, /overflow-y:\s*auto/u, "the complete browser must own the short-host scrollport");
  assert.match(list, /flex:\s*1 0 auto/u, "list height must come from the bounded current page instead of shrinking to zero");
  assert.match(list, /overflow-y:\s*visible/u, "rows must participate in the parent scrollport rather than a collapsed inner one");
  assert.doesNotMatch(shortHost, /(?:min-)?height:|padding:|display:\s*none|grid-template|mm-mode-(?:compact|audio|study)/u,
    "the repair must not fake list room, hide controls or change the player/display layouts");
});
