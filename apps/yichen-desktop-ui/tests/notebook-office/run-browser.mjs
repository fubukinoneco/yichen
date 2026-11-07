import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, relative, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";
import { createBuildOptions } from "../../../../tools/frontend/config.mjs";
import ExcelJS from "exceljs";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const playwrightModule = process.env.YICHEN_PLAYWRIGHT_MODULE ?? resolve(root, "test_programs/office_lightweight_20261026/node_modules/playwright/index.mjs");
const { chromium } = await import(pathToFileURL(playwrightModule).href);
const evidence = resolve(root, process.env.YICHEN_NOTEBOOK_OFFICE_EVIDENCE ?? ".validation/notebook-office-production-20261027-a01/browser");
const scope = process.env.YICHEN_NOTEBOOK_OFFICE_SCOPE ?? "all";
assert.ok(["all", "draft", "ui", "ui-aux", "polish"].includes(scope));
const output = resolve(evidence, "build"); await mkdir(output, { recursive: true });
const options = await createBuildOptions(output, { production: true, entryPointNames: ["office-exchange-worker", "office-writeback-worker"], metafile: true });
options.entryPoints.harness = resolve(root, "apps/yichen-desktop-ui/tests/notebook-office/browser-harness.tsx");
options.logLevel = "warning"; await build(options);
await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/office-writeback/fixtures.ts"], outfile: resolve(evidence, "fixtures.mjs"), bundle: true, packages: "external", platform: "node", format: "esm", target: "node24", logLevel: "warning" });
const { scalarFixture } = await import(pathToFileURL(resolve(evidence, "fixtures.mjs")).href), seed = await scalarFixture();
const csp = JSON.parse(await readFile(resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"), "utf8")).app.security.csp;
const html = '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/assets/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}body{overflow:hidden}</style></head><body><div id="root"></div><script type="module" src="/assets/harness.js"></script></body></html>';
const server = createServer(async (request, response) => {
  response.setHeader("Content-Security-Policy", csp);
  const path = new URL(request.url ?? "/", "http://localhost").pathname;
  if (path === "/") { response.setHeader("Content-Type", "text/html; charset=utf-8"); response.end(html); return; }
  const file = resolve(output, `.${path}`), inside = relative(output, file);
  if (!inside || inside.startsWith("..")) { response.writeHead(404).end(); return; }
  try { response.setHeader("Content-Type", { ".js": "text/javascript", ".css": "text/css", ".map": "application/json" }[extname(file)] ?? "application/octet-stream"); response.end(await readFile(file)); }
  catch { response.writeHead(404).end(); }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const url = `http://127.0.0.1:${server.address().port}/`;
let browser, page, phase = "launch";
const report = { csp, url, scope, pageErrors: [], violations: [], workerAttempts: [], workerClosures: [], workerAssets: [], remote: [], workers: [], checks: [], browserVersion: "" };
const snapshot = () => page.evaluate(() => window.notebookOffice.snapshot());
const fits = async label => {
  await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
  const result = await page.evaluate(() => [document.documentElement, document.querySelector(".notebook-view"), document.querySelector(".notebook-office-main")].filter(Boolean).map(node => ({ client: node.clientWidth, scroll: node.scrollWidth })));
  if (result.some(item => item.scroll > item.client + 1)) await writeFile(resolve(evidence, "overflow.json"), JSON.stringify(await page.evaluate(() => [...document.querySelectorAll("body *")].filter(node => node.getBoundingClientRect().right > innerWidth + 2).map(node => ({ tag: node.tagName, class: String(node.className), right: node.getBoundingClientRect().right, position: getComputedStyle(node).position })).slice(0, 60)), null, 2));
  assert.ok(result.every(item => item.scroll <= item.client + 1), `${label} ${JSON.stringify(result)}`); report.checks.push({ label, result });
};
const enterA1 = async text => {
  const main = page.locator(".office-workbook canvas");
  const all = await main.all(); let canvas;
  for (const item of all) { const box = await item.boundingBox(); if (box?.width > 100 && box.height > 100) { canvas = item; break; } }
  assert.ok(canvas, "real workbook canvas");
  await canvas.dblclick({ position: { x: 70, y: 34 } });
  await page.keyboard.press("Control+A"); await page.keyboard.insertText(text);
};
const assertPagedValues = probe => {
  for (const zone of ["header", "main", "footer"]) assert.deepEqual(probe.asyncData[zone], probe.syncData[zone], `${zone}: original synchronous/asynchronous document content`);
  const extras = value => Object.fromEntries(Object.entries(value).filter(([key]) => !["header", "main", "footer"].includes(key)));
  // Preserve the pinned SDK distinction rather than claiming its two whole DTOs are identical.
  assert.deepEqual(extras(probe.syncData), { graffiti: [] });
  assert.deepEqual(extras(probe.asyncData), {});
};
try {
  browser = await chromium.launch({ channel: "chrome", headless: true }); report.browserVersion = browser.version();
  const context = await browser.newContext({ viewport: { width: 1440, height: 960 } });
  await context.exposeBinding("recordOfficeViolation", (_, data) => report.violations.push(data));
  await context.exposeBinding("recordOfficeWorkerAttempt", (_, data) => report.workerAttempts.push(data));
  await context.addInitScript(() => {
    window.addEventListener("securitypolicyviolation", event => { void window.recordOfficeViolation({ directive: event.effectiveDirective, blocked: event.blockedURI, source: event.sourceFile, line: event.lineNumber, column: event.columnNumber }); });
    const NativeWorker = window.Worker;
    window.Worker = class extends NativeWorker { constructor(url, options) { void window.recordOfficeWorkerAttempt({ url: String(url), stack: new Error().stack }); super(url, options); } };
  });
  page = await context.newPage(); page.on("pageerror", error => report.pageErrors.push(error.stack ?? error.message));
  page.on("worker", worker => { report.workers.push(worker.url()); worker.on("close", () => report.workerClosures.push(worker.url())); });
  page.on("response", response => { if (new URL(response.url()).pathname.startsWith("/assets/canvas-editor-1.0.5/")) report.workerAssets.push({ url: response.url(), status: response.status() }); });
  page.on("request", request => { const target = new URL(request.url()); if (target.origin !== new URL(url).origin && !["data:", "blob:"].includes(target.protocol)) report.remote.push(target.href); });
  phase = "load-real-notebook"; await page.goto(url); await page.waitForFunction(() => window.notebookOffice?.snapshot().office && document.querySelector(".notebook-office-surface .office-workbook canvas"));
  let doc;
  if (scope === "all") {
  await fits("workbook desktop");
  phase = "native-keyboard-owner-save"; await enterA1("生产真实键入");
  await page.getByRole("button", { name: "保存 Office 文档", exact: true }).click();
  await page.waitForFunction(() => !window.notebookOffice.snapshot().office.dirty);
  doc = await page.evaluate(() => window.notebookOffice.read());
  assert.ok(JSON.stringify(doc.model.sheets).includes("生产真实键入"));
  const id = (await snapshot()).office.sessionId;
  phase = "mode-handoff"; await page.evaluate(() => window.notebookOffice.setMode("read"));
  assert.equal(await page.getByRole("button", { name: "保存 Office 文档", exact: true }).count(), 0);
  assert.equal(await page.locator(".notebook-office-surface .office-workbook").getAttribute("data-readonly"), "true");
  await page.evaluate(() => window.notebookOffice.setMode("quick"));
  assert.equal(await page.locator(".notebook-office-surface .office-workbook").getAttribute("data-readonly"), "false");
  await page.evaluate(() => window.notebookOffice.transfer("full_page"));
  assert.equal((await snapshot()).office.sessionId, id);
  await page.evaluate(() => window.notebookOffice.setMode("full"));
  assert.equal(await page.locator(".notebook-office-surface .office-workbook").getAttribute("data-readonly"), "false");
  await enterA1("生产真实键入·交接继续"); await page.getByRole("button", { name: "保存 Office 文档", exact: true }).click();
  await page.waitForFunction(() => !window.notebookOffice.snapshot().office.dirty);
  assert.ok(JSON.stringify((await page.evaluate(() => window.notebookOffice.read())).model.sheets).includes("交接继续"));
  await page.screenshot({ path: resolve(evidence, "workbook-desktop.png") });
  await page.setViewportSize({ width: 390, height: 844 }); await fits("workbook 390px"); await page.screenshot({ path: resolve(evidence, "workbook-narrow.png") });
  await page.setViewportSize({ width: 1440, height: 960 });
  }
  if (scope === "all") {
  phase = "library-page-switch"; await page.getByRole("button", { name: "文档库", exact: true }).click();
  await page.getByRole("button", { name: "返回当前文档", exact: true }).click();
  assert.ok(await page.locator(".office-workbook canvas").count());
  phase = "deck-and-paged"; await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.deck));
  await page.waitForSelector(".deck-editor"); await fits("deck desktop"); await page.screenshot({ path: resolve(evidence, "deck-desktop.png") });
  await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.paged));
  await page.waitForSelector(".engine-mount canvas");
  assert.equal((await snapshot()).doc.title, "旧分页文档");
  phase = "real-canvas-workers-and-directory-update";
  await page.getByRole("button", { name: "切换导航窗格", exact: true }).click();
  await page.locator(".document-navigation").getByTitle("Canvas heading initial", { exact: true }).waitFor({ state: "visible" });
  const initialPaged = await page.evaluate(() => window.notebookOffice.pagedProbe());
  assert.ok(initialPaged.outline.some(item => item.title === "Canvas heading initial"));
  assert.ok(initialPaged.wordCount > 0); assert.ok(initialPaged.groups.includes("canvas-real-group"));
  assertPagedValues(initialPaged);
  for (const token of ["header-preserved", "main-preserved", "footer-preserved"]) assert.ok(JSON.stringify(initialPaged.asyncData).includes(token));
  const updatedPaged = await page.evaluate(() => window.notebookOffice.updatePagedHeading());
  await page.locator(".document-navigation").getByTitle("Canvas heading updated", { exact: true }).waitFor({ state: "visible" });
  assert.equal(await page.locator(".document-navigation").getByTitle("Canvas heading initial", { exact: true }).count(), 0);
  assert.ok(updatedPaged.outline.some(item => item.title === "Canvas heading updated"));
  assert.ok(!updatedPaged.outline.some(item => item.title === "Canvas heading initial"));
  assertPagedValues(updatedPaged);
  phase = "real-canvas-destroy-and-notebook-remount";
  const disposedPaged = await page.evaluate(() => window.notebookOffice.destroyPagedAndReopen());
  assert.match(disposedPaged.disposedError, /text_editor\.disposed/); assert.equal(disposedPaged.distinctController, true);
  await page.waitForSelector(".engine-mount canvas");
  if (!await page.locator(".document-navigation").isVisible()) await page.getByRole("button", { name: "切换导航窗格", exact: true }).click();
  await page.locator(".document-navigation").getByTitle("Canvas heading updated", { exact: true }).waitFor({ state: "visible" });
  const reopenedPaged = await page.evaluate(() => window.notebookOffice.pagedProbe());
  assert.ok(reopenedPaged.outline.some(item => item.title === "Canvas heading updated"));
  assert.ok(reopenedPaged.groups.includes("canvas-real-group")); assert.ok(reopenedPaged.wordCount > 0);
  assertPagedValues(reopenedPaged);
  await page.screenshot({ path: resolve(evidence, "paged-workers-remounted.png") });
  for (const name of ["wordCount", "catalog", "group", "value"]) {
    const suffix = `/assets/canvas-editor-1.0.5/${name}.js`;
    assert.ok(report.workers.filter(worker => worker.endsWith(suffix)).length >= 2, `${name}: actual Worker created before and after destroy`);
    assert.ok(report.workerClosures.some(worker => worker.endsWith(suffix)), `${name}: destroyed Worker closed`);
    assert.ok(report.workerAssets.some(asset => asset.url.endsWith(suffix) && asset.status === 200), `${name}: self script loaded successfully`);
  }
  report.checks.push({ label: "four actual Canvas self workers respond; visible directory updates; real dispose and Notebook remount preserve content", visibleInitialTitle: "Canvas heading initial", visibleUpdatedTitle: "Canvas heading updated", initial: initialPaged, updated: updatedPaged, reopened: reopenedPaged, disposal: disposedPaged });
  await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.workbook));
  phase = "cold-library-reopen"; await page.evaluate(() => window.notebookOffice.freshReopen());
  doc = await page.evaluate(() => window.notebookOffice.read()); assert.ok(JSON.stringify(doc.model.sheets).includes("生产真实键入"));
  phase = "native-office-source-same-id-distinct-owner";
  const nativeBytes = await page.evaluate(() => window.notebookOffice.nativeBytes());
  const nativeOpened = await page.evaluate(data => window.notebookOffice.openSource("native-source.ycoffice", data), nativeBytes);
  assert.ok(nativeOpened.capabilities.includes("save"));
  await page.waitForSelector(".notebook-office-surface .office-workbook canvas");
  await enterA1("仅原生源文件修改"); await page.getByRole("button", { name: "保存 Office 文档", exact: true }).click();
  await page.waitForFunction(() => !window.notebookOffice.snapshot().office.dirty);
  assert.equal(await page.evaluate(() => window.notebookOffice.sourceWrites()), 1);
  const libraryUnchanged = await page.evaluate(() => window.notebookOffice.library().find(row => row.id === window.notebookOffice.ids.workbook));
  assert.ok(JSON.stringify(libraryUnchanged.nativeDocument.model.sheets).includes("生产真实键入"));
  assert.ok(!JSON.stringify(libraryUnchanged.nativeDocument.model.sheets).includes("仅原生源文件修改"));
  phase = "xlsx-source-noedit-real-engine-proof";
  const opened = await page.evaluate(data => window.notebookOffice.openSource("source-fixture.xlsx", data), Array.from(seed.bytes));
  assert.ok(opened.capabilities.includes("read")); assert.ok(!opened.capabilities.includes("save"));
  await page.getByRole("button", { name: "核验原处编辑", exact: true }).click();
  await page.waitForFunction(() => window.notebookOffice.snapshot().sourceCapabilities.actions.save.enabled || !!document.querySelector(".notebook-office-notice"));
  const admitted = await snapshot();
  if (!admitted.sourceCapabilities.actions.save.enabled) {
    await writeFile(resolve(evidence, "rejected-source-snapshot.json"), JSON.stringify({ snapshot: admitted, native: await page.evaluate(() => window.notebookOffice.read()) }, null, 2));
    throw new Error(`No-edit engine admission rejected: ${admitted.error || await page.locator(".notebook-office-notice").innerText()}`);
  }
  phase = "xlsx-native-existing-scalar-edit-save"; await enterA1("原文件更新");
  await page.getByRole("button", { name: "保存 Office 文档", exact: true }).click();
  await page.waitForFunction(() => !window.notebookOffice.snapshot().office.dirty || !!document.querySelector(".notebook-office-notice"));
  const saved = await snapshot(); assert.equal(saved.office.dirty, false, saved.error);
  assert.equal(await page.evaluate(() => window.notebookOffice.sourceWrites()), 2);
  const actualBytes = await page.evaluate(() => window.notebookOffice.savedFile()); await writeFile(resolve(evidence, "source-saved.xlsx"), new Uint8Array(actualBytes));
  const inspected = new ExcelJS.Workbook(); await inspected.xlsx.load(Buffer.from(actualBytes)); assert.equal(inspected.worksheets[0].getCell("A1").value, "原文件更新");
  await page.screenshot({ path: resolve(evidence, "xlsx-source-desktop.png") });
  phase = "source-readonly-permission"; await page.evaluate(data => window.notebookOffice.openSource("readonly.xlsx", data, false), Array.from(seed.bytes));
  assert.equal((await snapshot()).sourceCapabilities.actions.save.enabled, false);
  assert.equal(await page.getByRole("button", { name: "核验原处编辑", exact: true }).count(), 0);
  report.checks.push({ label: "real keyboard -> shared engine flush -> strict prepare -> original CAS writer -> independent ExcelJS reopen", value: inspected.worksheets[0].getCell("A1").value });
  assert.ok(report.workers.some(worker => worker.endsWith("/assets/office-exchange-worker.js")));
  assert.ok(report.workers.some(worker => worker.endsWith("/assets/office-writeback-worker.js")));
  assert.ok(report.workers.every(worker => new URL(worker).origin === new URL(url).origin));
  assert.ok(report.workerAttempts.every(attempt => { const target = new URL(attempt.url); return target.origin === new URL(url).origin && target.protocol === "http:"; }), "No blob/data Worker construction attempts are allowed");
  }
  if (scope === "all" || scope === "ui" || scope === "ui-aux") {
    const capture = async (name) => { await fits(name); await page.screenshot({ path: resolve(evidence, `${name}.png`) }); };
    const fileAction = async (label) => { await page.locator(".notebook-file-menu > summary").click(); await page.locator(".notebook-file-menu-items").getByRole("button", { name: label, exact: true }).click(); };
    if (scope !== "ui-aux") {
    phase = "ui-real-library";
    await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.workbook));
    await capture("workbook-ui-desktop");
    await page.getByRole("button", { name: "文档库", exact: true }).click();
    assert.equal(await page.locator(".library-create-strip > button").count(), 4);
    assert.equal(await page.getByRole("button", { name: "设置", exact: true }).count(), 0, "Office properties must not be labeled as global settings");
    await page.getByRole("searchbox", { name: "搜索文档", exact: true }).fill("生产");
    assert.equal(await page.locator(".library-document-row").count(), 2);
    await page.getByRole("searchbox", { name: "搜索文档", exact: true }).fill("");
    await page.getByRole("combobox", { name: "文档排序", exact: true }).selectOption("title");
    await capture("library-desktop");
    await page.getByRole("tab", { name: /^模板/ }).click();
    await capture("templates-desktop");
    await page.getByRole("tab", { name: /^来源/ }).click();
    assert.ok(await page.getByText("当前未启用独立的最近文件记录。", { exact: true }).isVisible());
    await capture("sources-desktop");
    await page.getByRole("tab", { name: /^文档/ }).click();
    await page.setViewportSize({ width: 390, height: 844 });
    await capture("library-narrow");
    assert.equal(await page.locator(".library-create-strip").evaluate(node => new Set([...node.children].map(child => Math.round(child.getBoundingClientRect().left))).size), 2);
    await page.setViewportSize({ width: 1440, height: 960 });
    await page.evaluate(() => { document.querySelector("#root").style.width = "560px"; });
    await capture("library-floating-560");
    assert.equal(await page.locator(".library-create-strip").evaluate(node => new Set([...node.children].map(child => Math.round(child.getBoundingClientRect().left))).size), 2);
    await page.evaluate(() => { document.querySelector("#root").style.width = "100%"; });
    phase = "ui-real-deck-commands";
    await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.deck));
    await page.getByRole("tab", { name: "插入", exact: true }).click();
    await page.getByRole("button", { name: "Rectangle", exact: true }).click();
    await page.getByRole("button", { name: "Toggle properties", exact: true }).click();
    await page.getByRole("spinbutton", { name: "Object x", exact: true }).fill("120");
    const changedDeck = await page.evaluate(() => window.notebookOffice.read());
    assert.equal(changedDeck.model.pages[0].elements.at(-1).x, 120);
    await capture("deck-properties-desktop");
    await page.getByRole("button", { name: "关闭演示属性", exact: true }).click();
    await page.getByRole("tab", { name: "开始", exact: true }).click();
    await page.getByRole("button", { name: "Undo", exact: true }).click();
    assert.notDeepEqual((await page.evaluate(() => window.notebookOffice.read())).model.pages[0].elements, changedDeck.model.pages[0].elements);
    await page.getByRole("button", { name: "Redo", exact: true }).click();
    assert.deepEqual((await page.evaluate(() => window.notebookOffice.read())).model.pages[0].elements, changedDeck.model.pages[0].elements);
    await capture("deck-ui-desktop");
    const canvasInk = await page.locator(".deck-page-frame canvas").first().evaluate(canvas => {
      const context = canvas.getContext("2d"), data = context.getImageData(0, 0, canvas.width, canvas.height).data;
      let ink = 0; for (let at = 0; at < data.length; at += 4) if (data[at + 3] && (data[at] < 230 || data[at + 1] < 230 || data[at + 2] < 230)) ink++;
      return { width: canvas.width, height: canvas.height, ink };
    });
    assert.ok(canvasInk.width > 100 && canvasInk.height > 100 && canvasInk.ink > 100, "actual deck canvas paints the inserted object");
    report.checks.push({ label: "deck task tabs call the existing controller; geometry, engine undo/redo and painted pixels", canvasInk });
    await page.getByRole("button", { name: "Start presentation", exact: true }).click();
    await page.getByRole("button", { name: "End presentation", exact: true }).click();
    await page.setViewportSize({ width: 390, height: 844 });
    await capture("deck-ui-narrow");
    await page.getByRole("button", { name: "Toggle properties", exact: true }).click();
    await capture("deck-properties-narrow");
    await page.getByRole("button", { name: "关闭演示属性", exact: true }).click();
    await page.setViewportSize({ width: 1440, height: 960 });
    }
    phase = "ui-native-paper-and-auxiliary-surfaces";
    await page.evaluate(() => window.notebookOffice.select(window.notebookOffice.ids.paged));
    await page.waitForSelector(".engine-mount canvas");
    if (scope !== "ui-aux") {
    await capture("paged-ui-desktop");
    if (!await page.locator(".document-navigation").isVisible()) await page.getByRole("button", { name: "切换导航窗格", exact: true }).click();
    await page.locator(".document-navigation").getByTitle(/Canvas heading/).first().waitFor({ state: "visible" });
    await page.locator(".document-navigation").getByRole("button", { name: "收起文档导航", exact: true }).click();
    await page.getByRole("button", { name: "切换记录窗格", exact: true }).click();
    await capture("notes-desktop");
    await page.getByRole("button", { name: "切换记录窗格", exact: true }).click();
    }
    await fileAction("文档属性"); await capture("properties-desktop"); await page.locator(".dialog").getByRole("button", { name: "关闭", exact: true }).click();
    await fileAction("设置"); await capture("settings-desktop"); await page.locator(".dialog").getByRole("button", { name: "关闭", exact: true }).click();
    await fileAction("导出文档"); await capture("export-desktop"); await page.locator(".dialog").getByRole("button", { name: "关闭", exact: true }).click();
    await fileAction("设计审查"); await capture("review-desktop"); await fileAction("返回当前文档");
    await page.setViewportSize({ width: 390, height: 844 }); await capture("paged-ui-narrow");
    await fileAction("文档属性"); await capture("properties-narrow"); await page.locator(".dialog").getByRole("button", { name: "关闭", exact: true }).click();
    await page.setViewportSize({ width: 1440, height: 960 });
    phase = "ui-original-source-library-and-status";
    await page.evaluate(() => window.notebookOffice.openSource("ui-source.txt", [...new TextEncoder().encode("只读来源夹具：内容与来源保持独立。")], false));
    await page.waitForSelector(".original-source-editor");
    assert.equal(await page.getByRole("button", { name: "保存回原文件", exact: true }).isDisabled(), true);
    await page.getByRole("button", { name: "文档库", exact: true }).click(); await capture("source-library-desktop");
    await fileAction("文件状态"); await page.getByRole("article", { name: "当前文件状态", exact: true }).waitFor(); await capture("source-status-desktop");
    await fileAction("来源属性"); await capture("source-properties-desktop");
    await page.getByRole("button", { name: "关闭属性", exact: true }).click();
    report.checks.push({ label: scope === "ui-aux" ? "remaining native auxiliary and original-source views" : "three real library branches, real Office and paged editors, task controls, auxiliary views and container-width layouts", passed: true });
  }
  if (scope === "polish") {
    phase = "workbook-status-projection";
    const engineStatus = page.locator(".office-workbook__status"), footerStatus = page.locator(".notebook-office-footer [role=status]");
    assert.equal(await engineStatus.isVisible(), false, "only the clean editable engine status is redundant");
    assert.equal(await footerStatus.count(), 0, "full mode has one owner save status in the file bar");
    assert.equal(await page.locator(".notebook-file-bar [role=status]").innerText(), "已保存");
    const sessionId = (await snapshot()).office.sessionId;
    await page.evaluate(() => window.notebookOffice.setMode("read"));
    assert.equal(await engineStatus.isVisible(), true); assert.equal(await engineStatus.innerText(), "只读");
    assert.equal(await footerStatus.innerText(), "已保存");
    await page.evaluate(() => window.notebookOffice.setMode("quick"));
    assert.equal(await engineStatus.isVisible(), false); assert.equal(await footerStatus.innerText(), "已保存");
    await page.evaluate(() => window.notebookOffice.setMode("full"));
    await enterA1("状态投影夹具"); await page.keyboard.press("Enter");
    await page.waitForFunction(() => window.notebookOffice.snapshot().office.dirty);
    assert.equal(await engineStatus.isVisible(), true); assert.equal(await engineStatus.innerText(), "未保存");
    assert.match(await page.locator(".notebook-file-bar [role=status]").innerText(), /未保存|正在保存/);
    await page.screenshot({ path: resolve(evidence, "workbook-dirty-state.png") });
    await page.evaluate(() => window.notebookOffice.save());
    await page.waitForFunction(() => !window.notebookOffice.snapshot().office.dirty);
    assert.equal(await engineStatus.isVisible(), false);
    assert.equal((await snapshot()).office.sessionId, sessionId);
    await fits("deduplicated workbook status"); await page.screenshot({ path: resolve(evidence, "workbook-status-desktop.png") });
    phase = "localized-source-reasons";
    await page.evaluate(() => window.notebookOffice.openSource("readonly-reasons.txt", [...new TextEncoder().encode("来源原因文案夹具")], false));
    await page.waitForSelector(".original-source-editor");
    await page.locator(".notebook-file-menu > summary").click();
    await page.locator(".notebook-file-menu-items").getByRole("button", { name: "文件状态", exact: true }).click();
    const reason = page.locator(".notebook-capability-reason").filter({ has: page.locator("code", { hasText: /^permission_denied$/ }) }).first();
    assert.equal(await reason.locator("summary").innerText(), "当前来源没有写入授权。");
    assert.equal(await reason.locator("code").isVisible(), false);
    await reason.locator("summary").click(); assert.equal(await reason.locator("code").innerText(), "permission_denied");
    await reason.locator("summary").click();
    await fits("localized capability status"); await page.screenshot({ path: resolve(evidence, "source-reasons-desktop.png") });
    report.checks.push({ label: "real dirty/readOnly projection preserved; only clean engine saved text hidden; known reasons reuse existing copy with inspectable original code", passed: true });
  }
  if (scope !== "polish") {
  phase = "empty-library-office-draft-recovery"; await page.evaluate(() => window.notebookOffice.openDraftOnly());
  await page.getByText("可恢复 Office 草稿（1）", { exact: true }).click();
  await page.getByRole("button", { name: "恢复 仅草稿的演示", exact: true }).click();
  await page.waitForFunction(() => window.notebookOffice.snapshot().office?.title === "仅草稿的演示" && !window.notebookOffice.snapshot().office.dirty && window.notebookOffice.snapshot().officeRecoveryDrafts.length === 0);
  await page.screenshot({ path: resolve(evidence, "recovered-draft-desktop.png") });
  report.checks.push({ label: "empty library exposes unsaved Office checkpoint; actual owner recovery/save removes stale notice", passed: true });
  }
  assert.deepEqual(report.pageErrors, []); assert.deepEqual(report.violations, []); assert.deepEqual(report.remote, []);
  report.phase = "passed"; await writeFile(resolve(evidence, "result.json"), JSON.stringify(report, null, 2));
  console.log(JSON.stringify({ status: "passed", evidence, checks: report.checks.length, browser: report.browserVersion }));
} catch (error) {
  report.phase = phase; report.failure = error.stack ?? String(error);
  if (page) { await page.screenshot({ path: resolve(evidence, "failure.png") }).catch(() => {}); report.snapshot = await snapshot().catch(() => null); }
  await writeFile(resolve(evidence, "failure.json"), JSON.stringify(report, null, 2)); throw error;
} finally {
  const cleanup = { browserWasLaunched: !!browser, browserDisconnected: false, httpServerClosed: false, createdWorkers: report.workers.length, closedWorkers: report.workerClosures.length };
  try { if (browser) { await browser.close(); cleanup.browserDisconnected = !browser.isConnected(); } }
  finally {
    await new Promise(done => server.close(done)); cleanup.httpServerClosed = !server.listening;
    cleanup.closedWorkers = report.workerClosures.length;
    await writeFile(resolve(evidence, "cleanup.json"), JSON.stringify(cleanup, null, 2));
  }
}
