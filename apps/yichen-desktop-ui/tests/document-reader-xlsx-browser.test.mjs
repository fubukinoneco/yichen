import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import ExcelJS from "exceljs";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, ".validation/notebook-mainline-20261026/xlsx-browser");

test("real XLSX Worker runs the shared reader without blocking the document view and releases on cancellation", { timeout: 120_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({
    absWorkingDir: root,
    entryPoints: {
      harness: "apps/yichen-desktop-ui/tests/browser/document-reader-xlsx-harness.ts",
      "assets/xlsx-worker": "apps/yichen-desktop-ui/src/tools/document-reader/xlsx-reader-worker.ts",
    },
    bundle: true, splitting: true, format: "esm", platform: "browser", outdir: output, logLevel: "warning",
  });
  const workbook = new ExcelJS.Workbook();
  const sheet = workbook.addWorksheet("Course table");
  sheet.addRow(["Term", "Explanation", "Practice"]);
  for (let index = 1; index <= 3_000; index += 1) sheet.addRow([`Term ${index}`, `Definition ${index}`, index]);
  sheet.getCell("D2").value = { formula: "C2+3", result: 4 };
  const bytes = new Uint8Array(await workbook.xlsx.writeBuffer());
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://127.0.0.1").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"></head><body><main>XLSX shared reader fixture</main><script type="module" src="/harness.js"></script></body></html>');
      } else if (path === "/fixture.xlsx") {
        response.setHeader("content-type", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet");
        response.end(bytes);
      } else if (/^\/(?:assets\/|chunks\/)?[a-zA-Z0-9_-]+\.js$/u.test(path)) {
        response.setHeader("content-type", "text/javascript");
        response.end(await readFile(resolve(output, path.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    const page = await browser.newPage();
    const errors = [];
    const urls = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => urls.push(request.url()));
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    await page.waitForFunction(() => globalThis.xlsxReaderHarness);
    const before = await page.evaluate(() => globalThis.xlsxReaderHarness.heartbeat());
    const result = await page.evaluate(() => globalThis.xlsxReaderHarness.read());
    const after = await page.evaluate(() => ({ heartbeat: globalThis.xlsxReaderHarness.heartbeat(), workers: globalThis.xlsxReaderHarness.activeWorkers() }));
    assert.equal(result.snapshot.format, "xlsx");
    assert.ok(result.pages.length > 1);
    assert.match(result.pages.map((entry) => entry.text).join("\n"), /Term 3000/u);
    assert.match(result.pages[0].text, /D2\t=C2\+3\t\[cached\] "4"/u);
    assert.equal(result.snapshot.presentation.fidelity, "plain_text_recovery");
    assert.equal(result.task.state, "succeeded");
    assert.ok(after.heartbeat - before > 2, "Main document event loop must remain responsive while the worker parses");
    assert.equal(after.workers, 0);
    const cancelled = page.evaluate(async () => {
      try { await globalThis.xlsxReaderHarness.read(); return "unexpected_success"; }
      catch (error) { return error.message; }
    });
    await page.waitForFunction(() => globalThis.xlsxReaderHarness.activeWorkers() > 0);
    await page.evaluate(() => globalThis.xlsxReaderHarness.cancel());
    assert.notEqual(await cancelled, "unexpected_success");
    await page.waitForFunction(() => globalThis.xlsxReaderHarness.activeWorkers() === 0);
    assert.deepEqual(errors, []);
    const origin = `http://127.0.0.1:${server.address().port}`;
    assert.deepEqual(urls.filter((url) => url !== "data:," && new URL(url).origin !== origin), [], "Only local and same-origin archive-worker requests are allowed");
    await writeFile(resolve(output, "metrics.json"), JSON.stringify({ durationMs: result.durationMs, heartbeatTicks: after.heartbeat - before, sourceBytes: bytes.byteLength, sections: result.pages.length, activeWorkersAfterSuccess: after.workers, requests: urls.length }, null, 2));
  } finally {
    await browser?.close();
    await new Promise((done) => server.close(done));
  }
});
