import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";
import ExcelJS from "exceljs";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_EDUCATION_BROWSER_OUTPUT_DIR || ".validation/education-component-b1-20261026/browser");

function blankPdf() {
  const objects = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 >>", "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>", "<< /Length 0 >>\nstream\n\nendstream"];
  let body = "%PDF-1.4\n"; const offsets = [0];
  for (const [index, object] of objects.entries()) { offsets.push(body.length); body += `${index + 1} 0 obj\n${object}\nendobj\n`; }
  const xref = body.length;
  body += `xref\n0 5\n0000000000 65535 f \n${offsets.slice(1).map(offset => `${String(offset).padStart(10, "0")} 00000 n \n`).join("")}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return new TextEncoder().encode(body);
}

test("production author renderer, real shared readers and host ownership survive eight pages, projection transfer and reopen", { timeout: 180_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: { harness: "apps/yichen-desktop-ui/tests/research-reader/browser-harness.tsx", "assets/xlsx-worker": "apps/yichen-desktop-ui/src/tools/document-reader/xlsx-reader-worker.ts" },
    bundle: true, splitting: true, jsx: "automatic", format: "esm", platform: "browser", outdir: output, chunkNames: "chunks/[name]-[hash]", logLevel: "warning" });
  const workbook = new ExcelJS.Workbook(); const sheet = workbook.addWorksheet("Education cells");
  sheet.addRow(["Concept", "Evidence", "Count"]);
  for (let index = 1; index <= 3_000; index++) sheet.addRow([`Concept ${index}`, `Exact evidence ${index}`, index]);
  const xlsx = new Uint8Array(await workbook.xlsx.writeBuffer());
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://127.0.0.1").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#app{width:100%;height:100%;margin:0}body{font-family:"Microsoft YaHei",sans-serif;background:var(--color-surface-content);color:var(--color-text-primary)}#app{overflow:hidden}</style></head><body><div id="app"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (path === "/fixture.xlsx") { response.end(xlsx); }
      else if (path === "/scanned.pdf") { response.end(blankPdf()); }
      else if (path === "/assets/pdf.worker.mjs") { response.setHeader("content-type", "text/javascript"); response.end(await readFile(resolve(root, "node_modules/pdfjs-dist/legacy/build/pdf.worker.mjs"))); }
      else if (/^\/(?:assets\/|chunks\/)?[a-zA-Z0-9_-]+\.(?:js|css)$/u.test(path)) { response.setHeader("content-type", path.endsWith(".css") ? "text/css" : "text/javascript"); response.end(await readFile(resolve(output, path.slice(1)))); }
      else response.writeHead(404).end();
    } catch (cause) { response.writeHead(500).end(String(cause)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser, page;
  const errors = [], requests = [];
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    page.setDefaultTimeout(10_000);
    page.on("pageerror", error => errors.push(error.message)); page.on("request", request => requests.push(request.url()));
    const started = performance.now();
    const origin = `http://127.0.0.1:${server.address().port}`;
    await page.goto(origin);
    await page.getByRole("button", { name: "导入阅读包", exact: true }).waitFor({ timeout: 10_000 }).catch(async cause => {
      await writeFile(resolve(output, "initial-failure.json"), JSON.stringify({ errors, html: await page.content() }, null, 2));
      throw cause;
    });
    assert.equal(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().loaded), false);
    await page.screenshot({ path: resolve(output, "education-empty-desktop.png") });
    await page.getByRole("button", { name: "选择研读原文", exact: true }).click();
    await page.getByRole("region", { name: "待研读原文" }).waitFor();
    assert.match(await page.locator(".rr-prepared-text").innerText(), /Shared original text/u);
    await page.getByRole("region", { name: "研究任务草稿", exact: true }).waitFor();
    await page.getByRole("textbox", { name: "读者层次", exact: true }).fill("A saved beginner profile");
    assert.equal(await page.getByRole("button", { name: "提交研究任务", exact: true }).isDisabled(), true);
    await page.screenshot({ path: resolve(output, "education-task-draft.png") });
    await page.evaluate(() => globalThis.researchReaderHarness.selectPackage());
    await page.getByRole("button", { name: "导入阅读包", exact: true }).click();
    const navigation = page.getByRole("navigation", { name: "研究阅读视图" }); await navigation.waitFor();
    const pages = ["阅读总览", "视觉小说", "课堂课件", "原文回查", "研究脉络", "相关文献", "随读提问", "阅读设置"];
    for (const name of pages) { await navigation.getByRole("button", { name, exact: true }).click(); await page.getByRole("main", { name, exact: true }).waitFor(); assert.ok((await page.getByRole("main", { name, exact: true }).innerText()).length > 10); }
    await navigation.getByRole("button", { name: "视觉小说", exact: true }).click();
    await page.getByRole("button", { name: "定位到本单元课件首页", exact: true }).click();
    await page.getByRole("button", { name: "从本单元开始阅读", exact: true }).click();
    await page.locator(".rr-mode-switch").getByRole("button", { name: "课件", exact: true }).click();
    const slidePicker = page.locator(".rr-slide-picker select");
    const firstSlide = await slidePicker.inputValue();
    await slidePicker.selectOption({ index: 2 });
    const independentCursors = await page.evaluate(() => globalThis.researchReaderHarness.snapshot().session);
    await page.locator(".rr-mode-switch").getByRole("button", { name: "视觉小说", exact: true }).click();
    assert.deepEqual(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().session), independentCursors);
    await page.screenshot({ path: resolve(output, "education-cursors-reading-desktop.png") });
    await page.locator(".rr-mode-switch").getByRole("button", { name: "课件", exact: true }).click();
    assert.deepEqual(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().session), independentCursors);
    await page.screenshot({ path: resolve(output, "education-cursors-courseware-desktop.png") });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: resolve(output, "education-cursors-courseware-narrow.png") });
    assert.ok(await page.evaluate(() => document.body.scrollWidth <= 391));
    await page.locator(".rr-mode-switch").getByRole("button", { name: "视觉小说", exact: true }).click();
    await page.screenshot({ path: resolve(output, "education-cursors-reading-narrow.png") });
    assert.ok(await page.evaluate(() => document.body.scrollWidth <= 391));
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.locator(".rr-mode-switch").getByRole("button", { name: "课件", exact: true }).click();
    await slidePicker.selectOption(firstSlide);
    await page.locator(".rr-mode-switch").getByRole("button", { name: "视觉小说", exact: true }).click();
    await page.getByRole("button", { name: "继续主线", exact: true }).click();
    await page.getByRole("button", { name: /先做一个判断/u }).click();
    await page.getByRole("button", { name: "继续主线", exact: true }).click();
    await page.getByRole("button", { name: "跳过本题", exact: true }).click();
    assert.equal((await page.evaluate(() => globalThis.researchReaderHarness.snapshot().session.attempts)).at(-1).outcome, "skipped");
    assert.ok(await page.getByText("本题已跳过，未记为答对。", { exact: true }).isVisible());
    await page.getByRole("button", { name: "导出阅读包与进度 JSON", exact: true }).click();
    await page.locator(".rr-export-location").waitFor();
    assert.match(await page.locator(".rr-export-location").innerText(), /resource-data\/test-person\/yichen\.research_reader\/[0-9a-f]{64}\/reading-session\.json/u);
    const explicitExport = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    assert.equal(explicitExport.resourcePaths.length, 1); assert.equal(explicitExport.calls.filter(command => command === "system_file_picker_save_resource_file").length, 1);
    assert.equal(explicitExport.calls.some(command => command === "system_file_picker_save_file"), false);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: resolve(output, "education-export-narrow.png") });
    const exportLayout = await page.evaluate(() => { const root = document.querySelector(".research-reader-component"); return { width: root.clientWidth, scroll: root.scrollWidth, body: document.body.scrollWidth }; });
    assert.ok(exportLayout.scroll <= exportLayout.width + 1); assert.ok(exportLayout.body <= 391);
    await page.setViewportSize({ width: 1280, height: 800 });
    await navigation.getByRole("button", { name: "随读提问", exact: true }).click();
    await page.getByRole("textbox", { name: "问题", exact: true }).fill("Preserve this question across views");
    assert.equal(await page.getByRole("button", { name: "提交问题", exact: true }).isDisabled(), true);
    await page.evaluate(() => globalThis.researchReaderHarness.transfer("full_page"));
    await page.getByRole("textbox", { name: "问题", exact: true }).waitFor(); assert.equal(await page.getByRole("textbox", { name: "问题", exact: true }).inputValue(), "Preserve this question across views");
    await page.screenshot({ path: resolve(output, "education-full-page.png") });
    await page.evaluate(() => globalThis.researchReaderHarness.transfer("window")); await page.getByRole("textbox", { name: "问题", exact: true }).waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.flush()); await page.reload(); await page.getByRole("textbox", { name: "问题", exact: true }).waitFor();
    assert.equal(await page.getByRole("textbox", { name: "问题", exact: true }).inputValue(), "Preserve this question across views");
    await page.evaluate(() => globalThis.researchReaderHarness.selectFixture("/fixture.xlsx", "course.xlsx"));
    await page.getByRole("button", { name: "选择研读原文", exact: true }).click();
    await page.waitForFunction(() => globalThis.researchReaderHarness.snapshot().prepared?.format === "xlsx");
    await page.getByRole("navigation", { name: "研究阅读视图" }).getByRole("button", { name: "原文回查", exact: true }).click();
    assert.match(await page.locator(".rr-prepared-text").innerText(), /A2\t"Concept 1"/u);
    const prepared = await page.evaluate(() => globalThis.researchReaderHarness.snapshot().prepared); assert.ok(prepared.source.blocks.some(block => block.text.includes("Concept 3000")));
    await page.evaluate(() => globalThis.researchReaderHarness.selectFixture("/scanned.pdf", "scanned.pdf"));
    await page.getByRole("button", { name: "选择研读原文", exact: true }).click();
    await page.getByRole("alert").filter({ hasText: "扫描 PDF" }).waitFor();
    assert.equal((await page.evaluate(() => globalThis.researchReaderHarness.snapshot().prepared)).fingerprint, prepared.fingerprint);
    await page.setViewportSize({ width: 390, height: 844 }); await page.screenshot({ path: resolve(output, "education-narrow.png") });
    const layout = await page.evaluate(() => { const root = document.querySelector(".research-reader-component"); return { width: root.clientWidth, scroll: root.scrollWidth, body: document.body.scrollWidth }; });
    assert.ok(layout.scroll <= layout.width + 1); assert.ok(layout.body <= 391);
    await page.evaluate(() => globalThis.researchReaderHarness.switchInstance("reader-browser-b")); await page.getByRole("button", { name: "导入阅读包", exact: true }).waitFor();
    assert.equal(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().loaded), false);
    assert.equal(await page.evaluate(() => globalThis.researchReaderHarness.snapshot().prepared), null);
    await page.evaluate(() => globalThis.researchReaderHarness.switchInstance("reader-browser-a")); await page.getByRole("navigation", { name: "研究阅读视图" }).waitFor();
    const metrics = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    assert.equal(metrics.activeWorkers, 0); assert.ok(metrics.releases >= 2);
    assert.deepEqual(metrics.calls.filter(command => /llm|workbench|beichen/u.test(command)), []);
    assert.deepEqual(errors, []);
    assert.deepEqual(requests.filter(url => url !== "data:," && new URL(url).origin !== origin), []);
    await writeFile(resolve(output, "metrics.json"), JSON.stringify({ ...metrics, explicitExport: { paths: explicitExport.resourcePaths, saveCalls: explicitExport.calls.filter(command => command === "system_file_picker_save_resource_file").length, layout: exportLayout }, initialAndScenarioMs: performance.now() - started, xlsxBytes: xlsx.byteLength, xlsxSections: prepared.source.blocks.length, pages: pages.length, nativeBackend: "isolated-tauri-mock", layout }, null, 2));
  } catch (cause) {
    if (page) {
      const state = await page.evaluate(async () => ({ snapshot: globalThis.researchReaderHarness?.snapshot(), metrics: globalThis.researchReaderHarness?.metrics(), probe: await globalThis.researchReaderHarness?.probeSource() })).catch(error => ({ evaluationFailure: String(error) }));
      await writeFile(resolve(output, "failure.json"), JSON.stringify({ errors, state, html: await page.content() }, null, 2));
      await page.screenshot({ path: resolve(output, "education-failure.png") });
    }
    throw cause;
  } finally { await browser?.close(); await new Promise(done => server.close(done)); }
});
