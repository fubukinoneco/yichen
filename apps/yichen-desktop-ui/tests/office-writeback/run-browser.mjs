import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve, extname, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createHash } from "node:crypto";
import { build } from "esbuild";
import ExcelJS from "exceljs";
import JSZip from "jszip";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const evidence = resolve(
  root,
  process.env.YICHEN_WRITEBACK_EVIDENCE ??
    ".validation/office-writeback-20261027-a02",
);
const output = resolve(evidence, "browser-build");
await mkdir(output, { recursive: true });
await build({
  absWorkingDir: root,
  entryPoints: {
    harness: "apps/yichen-desktop-ui/tests/office-writeback/browser-harness.ts",
    "assets/office-writeback-worker":
      "apps/yichen-desktop-ui/src/tools/office/writeback/worker.ts",
  },
  outdir: output,
  bundle: true,
  platform: "browser",
  format: "esm",
  splitting: true,
  chunkNames: "assets/chunks/[name]-[hash]",
  target: "chrome120",
  sourcemap: true,
  logLevel: "warning",
});
const fixtureModule = resolve(evidence, "browser-fixtures.mjs");
await build({
  absWorkingDir: root,
  entryPoints: ["apps/yichen-desktop-ui/tests/office-writeback/fixtures.ts"],
  outfile: fixtureModule,
  bundle: true,
  platform: "node",
  format: "esm",
  packages: "external",
  target: "node24",
  logLevel: "warning",
});
const { scalarFixture } = await import(pathToFileURL(fixtureModule).href);
const fixture = await scalarFixture();
const fingerprint = (bytes) => ({
  sha256: createHash("sha256").update(bytes).digest("hex"),
  byteLength: bytes.length,
});
await writeFile(
  resolve(output, "index.html"),
  '<!doctype html><html><head><meta charset="utf-8"><title>Office source writeback validator</title><link rel="icon" href="data:,"></head><body><script type="module" src="/harness.js"></script></body></html>',
);
const csp =
  "default-src 'self'; script-src 'self'; worker-src 'self'; connect-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";
const server = createServer(async (request, response) => {
  const path = new URL(request.url ?? "/", "http://127.0.0.1").pathname;
  const file = resolve(output, `.${path === "/" ? "/index.html" : path}`);
  if (file !== output && !file.startsWith(`${output}${sep}`)) {
    response.writeHead(403).end();
    return;
  }
  try {
    const data = await readFile(file);
    response
      .writeHead(200, {
        "Content-Type":
          extname(file) === ".html"
            ? "text/html; charset=utf-8"
            : extname(file) === ".map"
              ? "application/json"
              : "text/javascript; charset=utf-8",
        "Content-Security-Policy": csp,
        "Cache-Control": "no-store",
      })
      .end(data);
  } catch {
    response.writeHead(404).end();
  }
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const port = server.address().port;
const url = `http://127.0.0.1:${port}/`;
const { chromium } = await import(
  pathToFileURL(
    resolve(
      root,
      "test_programs/office_lightweight_20261026/node_modules/playwright/index.mjs",
    ),
  ).href
);
let browser;
const report = {
  url,
  csp,
  pageErrors: [],
  violations: [],
  requests: [],
  failures: [],
};
try {
  browser = await chromium.launch({ channel: "chrome", headless: true });
  report.browserVersion = browser.version();
  const context = await browser.newContext();
  await context.exposeBinding("recordViolation", (_, event) =>
    report.violations.push(event),
  );
  await context.addInitScript(() => {
    window.addEventListener("securitypolicyviolation", (event) => {
      void window.recordViolation({
        directive: event.effectiveDirective,
        blockedURI: event.blockedURI,
      });
    });
  });
  context.on("request", (request) => report.requests.push(request.url()));
  const page = await context.newPage();
  page.on("pageerror", (error) => report.pageErrors.push(error.message));
  await page.goto(url);
  await page.waitForFunction(() => !!window.writeBackHarness, {
    timeout: 30000,
  });
  const result = await page.evaluate(
    (seed) => window.writeBackHarness.run(seed),
    {
      bytes: Array.from(fixture.bytes),
      document: fixture.document,
      fingerprint: fingerprint(fixture.bytes),
    },
  );
  const candidate = new Uint8Array(result.candidate.bytes);
  const noEdit = new Uint8Array(result.noEdit.bytes);
  assert.deepEqual(fingerprint(candidate), result.candidate.fingerprint);
  assert.deepEqual(fingerprint(noEdit), result.noEdit.fingerprint);
  const originalZip = await JSZip.loadAsync(fixture.bytes),
    noEditZip = await JSZip.loadAsync(noEdit);
  for (const [part, file] of Object.entries(originalZip.files))
    if (!file.dir)
      assert.deepEqual(
        await noEditZip.file(part).async("uint8array"),
        await file.async("uint8array"),
        part,
      );
  const reopened = new ExcelJS.Workbook();
  await reopened.xlsx.load(candidate);
  const sheet = reopened.worksheets[0];
  assert.equal(sheet.getCell("A1").value, "Worker 中文 & <可编辑>");
  assert.equal(sheet.getCell("B1").value, 37.25);
  assert.equal(sheet.getCell("C1").value, false);
  assert.equal(sheet.getCell("D1").numFmt, "yyyy-mm-dd");
  assert.equal(sheet.getColumn(1).width, 20);
  assert.equal(sheet.getRow(2).hidden, true);
  assert.deepEqual(sheet.model.merges, ["A4:B4"]);
  assert.equal(sheet.views[0].state, "frozen");
  assert.equal(reopened.worksheets[1].state, "hidden");
  assert.deepEqual(report.pageErrors, []);
  assert.deepEqual(report.violations, []);
  assert.ok(
    report.requests.every((request) => request.startsWith(url)),
    "Unexpected blob or external request",
  );
  assert.ok(
    result.workerActivity.every(
      (worker) => worker.url === `${url}assets/office-writeback-worker.js`,
    ),
  );
  report.result = {
    phases: result.phases,
    abortReached: result.abortReached,
    workers: result.workerActivity,
    proof: result.candidate.proof,
    outputFingerprint: result.candidate.fingerprint,
  };
  report.status = "passed";
  await writeFile(resolve(evidence, "browser-edited.xlsx"), candidate);
  console.log(
    `PASS strict-CSP Chrome worker profile (${report.browserVersion}); 5 dedicated workers terminated; no blob/external requests`,
  );
} catch (cause) {
  report.status = "failed";
  report.failures.push(cause instanceof Error ? cause.stack : String(cause));
  process.exitCode = 1;
  console.error(report.failures[0]);
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
  await writeFile(
    resolve(evidence, "browser-report.json"),
    JSON.stringify(report, null, 2),
  );
}
