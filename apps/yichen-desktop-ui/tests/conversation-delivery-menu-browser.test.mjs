import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, dirname, resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import { createBuildOptions, root } from "../../../tools/frontend/config.mjs";

const workbenchNames = ["notes-clean-copy-with-a-long-name.docx", "review.docx"];
const nativeNames = ["delivered.docx", "legacy.docx"];
const scope = { project_id: "a".repeat(32), conversation_id: "b".repeat(32) };
const outputIds = ["c".repeat(32), "d".repeat(32)];
const nativeTarget = { kind: "native", id: "att_" + "e".repeat(32), requestId: "delivery-probe", name: nativeNames[0] };
const fixture = `
  import { createRoot } from "react-dom/client";
  import "./apps/yichen-desktop-ui/src/design/tokens.css";
  import "./apps/yichen-desktop-ui/src/styles.css";
  import "./apps/yichen-desktop-ui/src/modules/conversation/interactive-conversation.css";
  import { ConversationTargets } from "./apps/yichen-desktop-ui/src/ai/conversation-targets.js";
  import { ConversationNativeAttachment } from "./apps/yichen-desktop-ui/src/ai/conversation-content.js";
  import { InteractiveOriginalOutputs } from "./apps/yichen-desktop-ui/src/modules/conversation/interactive-original-outputs.js";
  const calls = window.deliveryCalls = [];
  const scope = ${JSON.stringify(scope)}, names = ${JSON.stringify(workbenchNames)}, ids = ${JSON.stringify(outputIds)};
  const nativeTarget = ${JSON.stringify(nativeTarget)}, legacyName = ${JSON.stringify(nativeNames[1])};
  const files = names.map((name, index) => ({ id: ids[index], name, size: 4, delivery: true, anchor: 0 }));
  const runtime = {
    list: async () => { throw new Error("unexpected list"); },
    open: async (...args) => { calls.push(["open", ...args]); },
    reveal: async (...args) => { calls.push(["reveal", ...args]); throw new Error("fixture: expired original"); },
  };
  const preview = async (...args) => {
    calls.push(["preview", ...args]);
    return { bytes: Uint8Array.of(80, 75, 3, 4), truncated: false };
  };
  const workbench = new URL(location.href).searchParams.get("host") === "workbench";
  const native = (target, capabilities) => <ConversationNativeAttachment target={target}
    attachment={{ attachmentId: target.id, transferId: "fixture", displayName: target.name, mediaKind: "file",
      sizeBytes: 4, temporary: true, capabilities }} save={async () => { calls.push(["save", target]); }} />;
  createRoot(document.getElementById("root")).render(<main>{workbench
    ? <InteractiveOriginalOutputs scope={scope} runtime={runtime} outputs={files} allowDelivery
        originalAccess={{ read: { preview, previewVisual: preview } }} />
    : <ConversationTargets.Provider value={{ fileAction: async (...args) => { calls.push(args); } }}>
        {native(nativeTarget, ["save_as"])}{native({ ...nativeTarget, id: "legacy", name: legacyName }, [])}
      </ConversationTargets.Provider>}</main>);
`;
const stage = "https://delivery-menu-fixture.invalid";
const html = `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
  <link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css">
  <style>main { position: absolute; inset: auto 8px 16px; max-width: 720px; margin-inline: auto; }</style>
  </head><body><div id="root"></div><script type="module" src="/fixture.js"></script></body></html>`;

async function menuGeometry(menu) {
  await menu.waitFor();
  return menu.evaluate((item) => {
    const { left, top, right, bottom } = item.getBoundingClientRect();
    return { left, top, right, bottom, inside: left >= 0 && top >= 0 && right <= innerWidth && bottom <= innerHeight,
      popoverOpen: item.matches(":popover-open") };
  });
}

test("both delivery-card hosts keep their target menu usable without a persistent action row", { timeout: 60_000 }, async (t) => {
  const scratch = process.env.YICHEN_ARTIFACT_OUTPUT, evidence = process.env.YICHEN_ARTIFACT_EVIDENCE;
  assert.ok(scratch && evidence && basename(scratch) === "scratch" && basename(evidence) === "evidence" &&
    dirname(scratch) === dirname(evidence) && dirname(dirname(scratch)) === resolve(root, ".tmp/managed-runs"),
  "Run under tools/dev/workspace_artifacts.py to isolate the browser test artifacts");
  const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const options = await createBuildOptions(scratch, { production: true, splitting: false, entryPointNames: [] });
  const output = await build({ ...options, stdin: { contents: fixture, loader: "tsx", resolveDir: root },
    outfile: resolve(scratch, "fixture.js"), outdir: undefined, sourcemap: false, write: false, logLevel: "warning" });
  const assets = new Map(output.outputFiles.map((asset) => [`/${basename(asset.path)}`, Buffer.from(asset.contents)]));
  const report = { surface: "Production React delivery cards and styles in Chromium; synthetic original/attachment ports only", cases: [] };
  let browser;
  try {
    browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
      args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
    report.browser = browser.version();
    for (const host of ["workbench", "beichen"]) for (const viewport of [{ width: 1120, height: 720 }, { width: 320, height: 340 }]) {
      await t.test(`${host} ${viewport.width}px`, async () => {
        const context = await browser.newContext({ viewport, serviceWorkers: "block" });
        const result = { host, viewport, errors: [], blocked: [] };
        report.cases.push(result);
        try {
          await context.route("**/*", async (route) => {
            const url = new URL(route.request().url());
            if (url.origin === stage && url.pathname === "/") return route.fulfill({ contentType: "text/html; charset=utf-8", body: html,
              headers: { "Content-Security-Policy": "default-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'none'" } });
            const body = url.origin === stage ? assets.get(url.pathname) : undefined;
            if (body) return route.fulfill({ body, contentType: url.pathname.endsWith(".css") ? "text/css" : "text/javascript" });
            result.blocked.push(url.href);
            return route.abort();
          });
          const page = await context.newPage();
          page.setDefaultTimeout(4_000);
          page.on("pageerror", (error) => result.errors.push(error.message));
          await page.goto(`${stage}/?host=${host}`);
          const workbench = host === "workbench";
          const names = workbench ? workbenchNames : nativeNames;
          const cards = page.locator("main button.conversation-delivery-card");
          const [first, second] = names.map((name) => cards.filter({ hasText: name }));
          await second.waitFor();
          result.buttonsBefore = await page.locator("main button").count();
          assert.equal(result.buttonsBefore, 2, "each file must have only its primary control outside preview");
          assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
          await first.click();
          assert.equal(await page.locator("dialog[open]").count(), 0, "DOCX keeps its direct open action");
          await first.press("Shift+F10");
          const menu = page.getByRole("menu", { name: names[0], exact: true });
          const items = menu.getByRole("menuitem");
          result.keyboardMenu = await menuGeometry(menu);
          assert.ok(result.keyboardMenu.inside && result.keyboardMenu.popoverOpen);
          assert.equal(await items.count(), workbench ? 4 : 5);
          assert.ok(await items.first().evaluate((item) => item === document.activeElement));
          await page.keyboard.press("Escape");
          await menu.waitFor({ state: "hidden" });
          assert.ok(await first.evaluate((card) => card === document.activeElement));
          const rect = await first.boundingBox();
          await first.click({ button: "right", position: { x: rect.width - 8, y: rect.height - 8 } });
          result.pointerMenu = await menuGeometry(menu);
          assert.ok(result.pointerMenu.inside);
          if (workbench && viewport.width === 320) await page.screenshot({ path: resolve(evidence, "workbench-320-menu.png") });
          if (workbench) {
            await page.keyboard.press("ArrowDown");
            assert.ok(await items.nth(1).evaluate((item) => item === document.activeElement));
            await page.keyboard.press("Enter");
            const modal = page.locator("dialog[open]");
            await modal.waitFor();
            assert.equal(await modal.locator("button.interactive-session__control").count(), 3, "preview retains open, save and reveal");
            await page.keyboard.press("Escape");
            await modal.waitFor({ state: "hidden" });
            await second.press("Shift+F10");
            await page.getByRole("menu", { name: names[1], exact: true }).getByRole("menuitem").last().click();
            await page.locator("main .interactive-originals [role=status]").waitFor();
          } else {
            await items.nth(2).click();
            await second.press("ContextMenu");
            const legacyMenu = page.getByRole("menu", { name: names[1], exact: true });
            await legacyMenu.waitFor();
            assert.equal(await legacyMenu.getByRole("menuitem").count(), 1, "legacy file does not gain desktop or save actions");
            await page.keyboard.press("Escape");
          }
          result.calls = await page.evaluate(() => window.deliveryCalls);
          assert.deepEqual(result.calls, workbench ? [["open", scope, outputIds[0]], ["preview", scope, outputIds[0]], ["reveal", scope, outputIds[1]]]
            : [[nativeTarget, "open"], [nativeTarget, "reveal"]]);
          assert.equal(await page.locator("main button").count(), 2, "closing the menu or preview must not reveal a second row");
          assert.deepEqual({ errors: result.errors, blocked: result.blocked }, { errors: [], blocked: [] });
        } catch (error) {
          result.failure = String(error);
          throw error;
        } finally { await context.close(); }
      });
    }
  } finally {
    await browser?.close();
    await writeFile(resolve(evidence, "delivery-menu-browser.json"), JSON.stringify(report, null, 2));
  }
});
