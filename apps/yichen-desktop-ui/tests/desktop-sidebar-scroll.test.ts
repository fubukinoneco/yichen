import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

const css = readFileSync(
  resolve(process.cwd(), "apps/yichen-desktop-ui/src/styles.css"),
  "utf8",
);

function rule(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const body = css.match(new RegExp(`${escaped}\\s*\\{([^}]+)\\}`));
  assert.ok(body, `Missing shared shell rule: ${selector}`);
  return body[1] ?? "";
}

test("sidebar owns fallback scrolling without depending on a page class", () => {
  const sidebar = rule(".system-sidebar");
  assert.match(sidebar, /min-height:\s*0/);
  assert.match(sidebar, /overflow-x:\s*hidden/);
  assert.match(sidebar, /overflow-y:\s*auto/);
  assert.doesNotMatch(sidebar, /container(?:-type)?:/);
  assert.match(rule(".sidebar-surface"), /height:\s*100%/);
  assert.match(rule(".sidebar-list"), /overflow:\s*auto/);
});

test("short sidebars switch shared scroll ownership instead of nesting scrollbars", () => {
  assert.match(css, /@media\s*\(max-height:\s*550px\)/);
  const child = rule(".system-sidebar > :first-child");
  assert.match(child, /height:\s*auto/);
  assert.match(child, /min-height:\s*100%/);
  assert.match(child, /overflow:\s*visible/);
});

test("zoomed shell remains viewport-bounded while fixed rail headers stay outside the scrollport", () => {
  assert.match(rule(".authenticated-shell"), /min-height:\s*0/);
  assert.match(rule(".desktop-system"), /min-height:\s*0/);
  assert.match(
    rule(".identity-workspace-rail"),
    /grid-template-rows:\s*144px 126px minmax\(0, 1fr\)/,
  );
  assert.match(rule(".system-toolbar"), /overflow-y:\s*auto/);
  assert.match(rule(".system-toolbar-group"), /flex-shrink:\s*0/);
});
