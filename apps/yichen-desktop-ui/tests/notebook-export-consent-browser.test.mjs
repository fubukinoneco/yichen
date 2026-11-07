import assert from "node:assert/strict";
import { mkdir, readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_NOTEBOOK_EXPORT_OUTPUT_DIR || ".notebook-build/notebook-export-consent-browser");
const harness =
  "apps/yichen-desktop-ui/tests/browser/notebook-export-consent-harness.tsx";
const exporter = resolve(
  root,
  "apps/yichen-desktop-ui/tests/browser/notebook-export-consent-exporter.ts",
);

test("NativeExportPanel binds consent and prepared bytes to the exact document, surface, format and full loss report", {
  timeout: 60_000,
}, async (context) => {
  await mkdir(output, { recursive: true });
  await build({
    absWorkingDir: root,
    entryPoints: [harness],
    bundle: true,
    format: "esm",
    platform: "browser",
    outfile: resolve(output, "harness.js"),
    plugins: [
      {
        name: "memory-only-exporter",
        setup(builder) {
          builder.onResolve(
            { filter: /standard-tools\/document-io\.js$/ },
            () => ({ path: exporter }),
          );
        },
      },
    ],
  });
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(
    automation
      ? pathToFileURL(resolve(automation, "index.mjs")).href
      : "playwright"
  );
  const server = createServer(async (request, response) => {
    if (request.url === "/") {
      response.setHeader("content-type", "text/html;charset=utf-8");
      response.end(
        '<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Notebook export consent contract</title><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#root{width:100%;height:100%;margin:0}</style></head><body><main id="root"></main><script type="module" src="/harness.js"></script></body></html>',
      );
      return;
    }
    if (!["/harness.js", "/harness.css"].includes(request.url)) {
      response.writeHead(404).end();
      return;
    }
    try {
      response.setHeader("content-type", request.url.endsWith(".css") ? "text/css" : "text/javascript");
      response.end(await readFile(resolve(output, request.url.slice(1))));
    } catch (error) {
      response.writeHead(500).end(String(error));
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  let browser;
  const errors = [];
  const consoleErrors = [];
  try {
    browser = await chromium.launch({
      headless: true,
      ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH
        ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH }
        : {}),
    });
    const address = server.address();
    assert.ok(address && typeof address !== "string");
    const page = await browser.newPage();
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error") consoleErrors.push(message.text());
    });
    await page.goto(`http://127.0.0.1:${address.port}/`);
    await page.waitForFunction(() => window.notebookExportConsent);
    const format = page.getByRole("combobox");
    const consent = page.getByRole("checkbox");
    const generate = page.locator(".notebook-export-actions .primary");
    const snapshot = () =>
      page.evaluate(() => window.notebookExportConsent.snapshot());
    const setFlow = (flowId) =>
      page.evaluate(
        (value) => window.notebookExportConsent.setFlow(value),
        flowId,
      );

    await format.selectOption("docx");
    assert.equal(await consent.isChecked(), false);
    assert.equal(await generate.isDisabled(), true);
    await consent.check();
    assert.equal(await generate.isEnabled(), true);
    await setFlow("leaf-a");
    assert.equal(
      await consent.isChecked(),
      false,
      "Surface changes must revoke old consent even when summaries match.",
    );
    assert.equal(await generate.isDisabled(), true);
    await consent.check();
    await setFlow("leaf-b");
    assert.equal(await consent.isChecked(), false);
    assert.equal(await generate.isDisabled(), true);
    await consent.check();
    await format.selectOption("markdown");
    assert.equal(
      await consent.isChecked(),
      false,
      "Format changes must revoke old consent.",
    );
    assert.equal(await generate.isDisabled(), true);
    await consent.check();
    await page.evaluate(() =>
      window.notebookExportConsent.replaceDocumentSnapshot(),
    );
    assert.equal(
      await consent.isChecked(),
      false,
      "Document snapshot changes must revoke old consent.",
    );
    assert.equal(await generate.isDisabled(), true);
    assert.deepEqual((await snapshot()).calls, []);
    assert.deepEqual((await snapshot()).saves, []);

    await page.evaluate(() => {
      window.notebookExportConsent.reset();
      window.notebookExportConsent.setAdditionalLoss(true);
    });
    await format.selectOption("docx");
    await consent.check();
    await generate.click();
    await page.waitForFunction(() =>
      document.querySelector(".notebook-export-message"),
    );
    assert.equal(
      await consent.isChecked(),
      false,
      "A full conversion report with an additional loss requires new consent.",
    );
    assert.equal(await generate.isDisabled(), true);
    assert.ok(
      (await page.locator(".export-warnings").textContent()).includes(
        "content.main[0].extension.payload.completeAdditionalField",
      ),
    );
    assert.ok(
      (await page.locator(".export-warnings").textContent()).includes(
        "main:docx:additional-loss-visible-in-full-report",
      ),
    );
    assert.equal((await snapshot()).saves.length, 0);
    assert.equal((await snapshot()).calls.length, 1);
    await consent.check();
    await setFlow("leaf-a");
    assert.equal(await consent.isChecked(), false);
    assert.equal(await generate.isDisabled(), true);
    assert.equal(
      (await page.locator(".export-warnings").textContent()).includes(
        "main:docx:additional-loss-visible-in-full-report",
      ),
      false,
      "Prepared reports must not cross surfaces.",
    );
    await consent.check();
    await generate.click();
    await page.waitForFunction(
      () => window.notebookExportConsent.snapshot().calls.length === 2,
    );
    assert.equal(await consent.isChecked(), false);
    assert.equal((await snapshot()).saves.length, 0);
    assert.ok(
      (await page.locator(".export-warnings").textContent()).includes(
        "leaf-a:docx:additional-loss-visible-in-full-report",
      ),
    );
    await consent.check();
    await generate.click();
    await page.waitForFunction(
      () => window.notebookExportConsent.snapshot().saves.length === 1,
    );
    let state = await snapshot();
    assert.equal(
      state.calls.length,
      2,
      "The same confirmed surface may reuse its own prepared bytes.",
    );
    assert.equal(JSON.parse(state.saves[0].text).flowId, "leaf-a");
    await setFlow("main");
    assert.equal(await consent.isChecked(), false);
    await consent.check();
    await generate.click();
    await page.waitForFunction(
      () => window.notebookExportConsent.snapshot().calls.length === 3,
    );
    assert.equal(await consent.isChecked(), false);
    assert.equal((await snapshot()).saves.length, 1);
    await consent.check();
    await generate.click();
    await page.waitForFunction(
      () => window.notebookExportConsent.snapshot().saves.length === 2,
    );
    state = await snapshot();
    assert.equal(state.calls.length, 3);
    assert.equal(JSON.parse(state.saves[1].text).flowId, "main");
    assert.equal(
      state.documentsUnchanged,
      true,
      "All frozen authoritative document snapshots must stay byte-for-byte unchanged.",
    );
    assert.deepEqual(errors, []);
    assert.deepEqual(consoleErrors, []);
    context.diagnostic(
      JSON.stringify({
        checked: [
          "document-snapshot",
          "surface",
          "format",
          "additional-loss-reconfirmation",
          "prepared-bytes-isolation",
          "authoritative-document-unchanged",
        ],
        exporterCalls: state.calls,
        saves: state.saves.map((save) => JSON.parse(save.text)),
        errors,
        consoleErrors,
      }),
    );
    await page.evaluate(() => window.notebookExportConsent.reset());
    await format.selectOption("pdf");
    assert.equal(await generate.isDisabled(), true);
    await consent.check();
    await setFlow("leaf-a");
    assert.equal(await consent.isChecked(), false);
    await consent.check();
    await page.evaluate(() => window.notebookExportConsent.replaceDocumentSnapshot());
    assert.equal(await consent.isChecked(), false);
    await consent.check();
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.screenshot({ path: resolve(output, "pdf-export-desktop.png") });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.screenshot({ path: resolve(output, "pdf-export-narrow.png") });
    assert.ok(await page.evaluate(() => document.body.scrollWidth <= 391));
    await generate.click();
    await page.waitForFunction(() => window.notebookExportConsent.snapshot().saves.length === 1);
    const pdf = await snapshot();
    assert.equal(pdf.pdfCalls, 1); assert.equal(pdf.pdfCaptures, 1); assert.equal(pdf.closeCount, 1);
    assert.equal(pdf.saves[0].extension, "pdf"); assert.equal(pdf.saves[0].mime, "application/pdf");
    assert.equal(pdf.documentsUnchanged, true);
    await page.evaluate(() => { window.notebookExportConsent.reset(); window.notebookExportConsent.setSaveOutcome("cancelled"); });
    await format.selectOption("pdf"); await consent.check(); await generate.click();
    await page.waitForFunction(() => document.querySelector(".notebook-export-message")?.textContent.includes("已取消保存"));
    assert.equal((await snapshot()).closeCount, 0); assert.equal((await snapshot()).saves.length, 0);
    await page.evaluate(() => { window.notebookExportConsent.reset(); window.notebookExportConsent.setPdfReadFailure(true); });
    await format.selectOption("pdf"); await consent.check(); await generate.click();
    await page.waitForFunction(() => document.querySelector(".notebook-export-message")?.textContent.includes("fixture.pdf_capture_changed"));
    assert.equal((await snapshot()).pdfCalls, 0); assert.equal((await snapshot()).saves.length, 0);
    await page.evaluate(() => window.notebookExportConsent.setPdfUnavailable(true));
    assert.equal(await generate.isDisabled(), true);
    assert.deepEqual(errors, []); assert.deepEqual(consoleErrors, []);
    context.diagnostic("PDF UI: bound consent, cancellation, failed capture and unavailable surface passed; converter/save are explicit memory fixtures, not native PDF evidence.");
  } finally {
    await browser?.close();
    await new Promise((resolve) => server.close(resolve));
  }
});
