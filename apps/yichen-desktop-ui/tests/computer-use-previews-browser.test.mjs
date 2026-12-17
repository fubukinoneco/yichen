import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { basename, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const details = { width: 400, height: 200, pixel: [50, 132, 125, 255] };
const view = (page, row) => page.locator(`#record-${row}`).getByRole("button", { name: "查看图像", exact: true });
const probeState = (page) => page.evaluate(() => window.previewProbe.state());
const nextFrames = (page) => page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));

async function decode(image) {
  await image.evaluate((item) => item.decode());
  return image.evaluate((item) => {
    const sample = document.createElement("canvas");
    sample.width = sample.height = 1;
    const context = sample.getContext("2d");
    context.drawImage(item, 380, 180, 1, 1, 0, 0, 1, 1);
    return { width: item.naturalWidth, height: item.naturalHeight, pixel: [...context.getImageData(0, 0, 1, 1).data] };
  });
}

async function openModal(page, row) {
  await view(page, row).click();
  const dialog = page.getByRole("dialog", { name: "截图预览" });
  await dialog.waitFor();
  return dialog;
}

test("Computer Use previews only expose current visible tool receipts as temporary local images", { timeout: 100_000 }, async (t) => {
  const bundle = await build({ absWorkingDir: root, bundle: true, write: false, platform: "browser", format: "esm",
    jsx: "automatic", outdir: process.env.YICHEN_ARTIFACT_OUTPUT ?? resolve(root, ".tmp/cu-preview-ui"),
    entryPoints: { harness: "apps/yichen-desktop-ui/tests/fixtures/computer-use-previews-browser.tsx" },
    define: { "process.env.NODE_ENV": '"production"' } });
  const assets = new Map(bundle.outputFiles.map((file) => [`/${basename(file.path)}`, file.contents]));
  const server = createServer((request, response) => {
    if (request.url === "/") {
      response.setHeader("content-type", "text/html; charset=utf-8");
      return response.end(`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"></head><body style="margin:0"><div id="root"></div><script type="module" src="/harness.js"></script></body></html>`);
    }
    const asset = assets.get(request.url);
    if (asset === undefined) return response.writeHead(404).end();
    response.setHeader("content-type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
    response.end(asset);
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  t.after(() => new Promise((done) => server.close(done)));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const browser = await chromium.launch({ headless: true,
    ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
  t.after(() => browser.close());
  const report = { surface: "Headless Chromium, production React and TypeScript Tauri bridge, synthetic native replies",
    browser: browser.version(), results: {} };
  if (process.env.YICHEN_ARTIFACT_EVIDENCE) {
    t.after(() => writeFile(resolve(process.env.YICHEN_ARTIFACT_EVIDENCE, "computer-use-preview-ui.json"), JSON.stringify(report, null, 2)));
  }

  async function visit(testCase, viewport, clock = false) {
    const page = await browser.newPage({ viewport });
    const errors = [], external = [];
    page.setDefaultTimeout(8_000);
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/*", (route) => {
      if (new URL(route.request().url()).origin === origin) return route.continue();
      external.push(route.request().url());
      return route.abort();
    });
    testCase.after(async () => {
      await page.close();
      assert.deepEqual({ errors, external }, { errors: [], external: [] });
    });
    if (clock) await page.clock.install();
    await page.goto(origin);
    await page.waitForFunction(() => window.previewProbe?.state().lists.length >= 2);
    return page;
  }

  await t.test("a late read-only click notifies only its local request and neither issues nor replays a capture", async (caseTest) => {
    const page = await visit(caseTest, { width: 800, height: 600 }, true);
    await view(page, "beichen").waitFor();
    const before = await probeState(page);
    const notice = page.getByRole("status");
    for (const mismatch of [{ workspace_id: "other" }, { session_id: "other" }, { request_id: "other" }, { expired: 1 }]) {
      await page.evaluate((value) => window.previewProbe.late(value), mismatch);
      await nextFrames(page);
      assert.equal(await notice.count(), 0);
    }
    await page.evaluate(() => window.previewProbe.late());
    assert.match(await notice.innerText(), /确认已超时，本次允许未生效/u);
    await page.clock.fastForward(10_100);
    await notice.waitFor({ state: "detached" });
    await page.evaluate(() => window.previewProbe.late({ expired: false }));
    assert.match(await notice.innerText(), /申请已失效/u);
    assert.equal((await probeState(page)).reads.length, before.reads.length);
    await page.evaluate(() => window.previewProbe.scope("workbench"));
    await notice.waitFor({ state: "detached" });
  });

  for (const viewport of [{ width: 1100, height: 760 }, { width: 320, height: 470 }]) {
    await t.test(`visible receipts, modal and transfer restrictions at ${viewport.width}px`, async (caseTest) => {
      const page = await visit(caseTest, viewport);
      const target = view(page, "beichen");
      await target.waitFor();
      const initial = await probeState(page);
      assert.equal(initial.reads.length, 1);
      assert.equal(initial.listeners, 1);
      for (const row of ["none", "offscreen", "unavailable", "expired", "workbench"]) assert.equal(await view(page, row).count(), 0, row);
      const thumb = target.locator("img");
      assert.deepEqual(await decode(thumb), details);
      assert.equal(await thumb.evaluate((node) => node.src.startsWith("blob:")), true);
      const thumbUrl = initial.active[0];
      assert.equal(await thumb.getAttribute("src"), thumbUrl);
      const dialog = await openModal(page, "beichen");
      const full = dialog.getByRole("img", { name: "工具截图" });
      assert.deepEqual(await decode(full), details);
      const panel = await dialog.boundingBox();
      assert.ok(panel.width <= viewport.width && panel.height <= viewport.height && panel.x >= 0 && panel.y >= 0);
      const fullUrl = await full.getAttribute("src");
      assert.notEqual(fullUrl, thumbUrl);
      assert.equal((await probeState(page)).reads.length, 1, "modal reuses already read bytes");
      assert.equal(await page.locator("a[download], a[href^='blob:']").count(), 0);
      for (const image of [thumb, full]) assert.deepEqual(await image.evaluate((node) => ({ draggable: node.draggable,
        menuBlocked: !node.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })),
        dragBlocked: !node.dispatchEvent(new DragEvent("dragstart", { bubbles: true, cancelable: true })) })),
        { draggable: false, menuBlocked: true, dragBlocked: true });
      if (viewport.width === 320) await dialog.getByRole("button", { name: "关闭预览" }).click();
      else await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "detached" });
      assert.deepEqual((await probeState(page)).active, [thumbUrl]);
      assert.ok((await probeState(page)).released.includes(fullUrl));

      await page.evaluate(() => window.previewProbe.scope("beichen"));
      await nextFrames(page);
      assert.deepEqual((await probeState(page)).lists, initial.lists, "an equivalent scope must not restart listing");
      await page.evaluate(() => window.previewProbe.scroll(true));
      await view(page, "offscreen").waitFor();
      await target.waitFor({ state: "detached" });
      const afterScroll = await probeState(page);
      assert.equal(afterScroll.reads.length, 2);
      assert.ok(afterScroll.released.includes(thumbUrl));
      assert.equal(afterScroll.active.length, 1);
      report.results[`width_${viewport.width}`] = { exactRequest: true, decodedThumbnailAndModal: true, modalFits: true,
        transferBlocked: true, independentModalRelease: true, viewportReadAndRelease: true };
    });
  }

  await t.test("scope switches discard late native bytes and do not replace tool records", async (caseTest) => {
    const page = await visit(caseTest, { width: 850, height: 650 });
    await view(page, "beichen").waitFor();
    await page.evaluate(() => {
      const h = window.previewProbe;
      h.holdRead(h.refs.offscreen);
      h.scroll(true);
    });
    await page.waitForFunction(() => window.previewProbe.state().readHeld);
    await page.evaluate(() => { window.previewProbe.scope("workbench"); window.previewProbe.scroll(false); });
    await view(page, "workbench").waitFor();
    const current = await probeState(page);
    assert.equal(current.reads.length, 3, "no extra reads for near-match Workbench receipts");
    const wbRef = await page.evaluate(() => window.previewProbe.refs.workbench);
    assert.deepEqual(current.reads.filter(({ scope }) => scope.host === "workbench").map(({ ref }) => ref), [wbRef]);
    await page.evaluate(() => window.previewProbe.releaseRead());
    await nextFrames(page);
    assert.deepEqual((await probeState(page)).active, current.active, "a late prior-scope read cannot make a blob URL");
    assert.equal((await probeState(page)).created.length, current.created.length);

    const dialog = await openModal(page, "workbench");
    await page.evaluate(() => window.previewProbe.scope(null));
    await dialog.waitFor({ state: "detached" });
    await view(page, "workbench").waitFor({ state: "detached" });
    const closed = await probeState(page);
    assert.deepEqual(closed.active, []);
    assert.equal(closed.listeners, 0);
    assert.equal(closed.mountCount, 1);
    assert.match(await page.locator("#record-workbench").textContent(), /Workbench record/u);
    report.results.scope = { exactWorkbenchTriple: true, lateBytesIgnored: true, nullScopeRevokesBoth: true, recordsPreserved: true };
  });

  await t.test("expiry and native invalidation close previews without resurrecting old metadata", async (caseTest) => {
    const page = await visit(caseTest, { width: 850, height: 650 }, true);
    await view(page, "beichen").waitFor();
    const original = await probeState(page);
    await page.evaluate(() => window.previewProbe.expireIn(window.previewProbe.refs.visible, 30_000));
    await page.waitForFunction((url) => {
      const { active } = window.previewProbe.state();
      return active.length === 1 && active[0] !== url;
    }, original.active[0]);
    const modal = await openModal(page, "beichen");
    await modal.getByRole("img").evaluate((item) => item.decode());
    await page.clock.fastForward(30_100);
    await modal.waitFor({ state: "detached" });
    await view(page, "beichen").waitFor({ state: "detached" });
    assert.deepEqual((await probeState(page)).active, []);
    assert.match(await page.locator("#record-beichen").textContent(), /Beichen record/u);

    await page.evaluate(() => window.previewProbe.scope("workbench"));
    await view(page, "workbench").waitFor();
    await page.evaluate(() => { const h = window.previewProbe; h.holdList(); h.emit(); });
    await page.waitForFunction(() => window.previewProbe.state().listHeld);
    await view(page, "workbench").waitFor({ state: "detached" });
    assert.deepEqual((await probeState(page)).active, []);
    const approved = (await probeState(page)).reads.length;
    await page.evaluate(() => { const h = window.previewProbe; h.revoke(h.refs.workbench); h.releaseList(); });
    await nextFrames(page);
    assert.equal(await view(page, "workbench").count(), 0);
    assert.equal((await probeState(page)).reads.length, approved);
    assert.deepEqual((await probeState(page)).active, []);
    report.results.expiry = { closesModalAndThumbnail: true, invalidationRevokesBeforeList: true, lateMetadataIgnored: true };
  });
});
