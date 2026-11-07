import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, relative, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";
import ExcelJS from "exceljs";
import JSZip from "jszip";
import { createBuildOptions } from "../../../tools/frontend/config.mjs";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(
  root,
  ".validation/office-detection-20261027-a01/browser",
);

test("source detection runs the original detector in the existing self worker without changing conversion budgets", {
  timeout: 90_000,
}, async () => {
  await mkdir(output, { recursive: true });
  const workerBuild = await createBuildOptions(output, {
    production: true,
    entryPointNames: ["office-exchange-worker"],
    splitting: false,
  });
  workerBuild.logLevel = "silent";
  await build(workerBuild);
  const harnessBuild = await createBuildOptions(output, {
    production: true,
    entryPointNames: [],
  });
  harnessBuild.logLevel = "silent";
  harnessBuild.entryPoints = {
    harness: resolve(
      root,
      "apps/yichen-desktop-ui/tests/browser/office-source-detection-harness.ts",
    ),
  };
  await build(harnessBuild);
  const workbook = new ExcelJS.Workbook();
  workbook.addWorksheet("Actual source").addRow(["Native metadata", 7]);
  const xlsx = [...new Uint8Array(await workbook.xlsx.writeBuffer())];
  const epubZip = new JSZip();
  epubZip.file("mimetype", "application/epub+zip");
  epubZip.file(
    "META-INF/container.xml",
    '<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles/></container>',
  );
  const epub = [
    ...(await epubZip.generateAsync({
      type: "uint8array",
      compression: "DEFLATE",
    })),
  ];
  const cbzZip = new JSZip();
  cbzZip.file(
    "page-1.png",
    Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
      "base64",
    ),
  );
  const cbz = [
    ...(await cbzZip.generateAsync({
      type: "uint8array",
      compression: "DEFLATE",
    })),
  ];
  const csp = JSON.parse(
    await readFile(
      resolve(root, "apps/yichen-desktop/src-tauri/tauri.conf.json"),
      "utf8",
    ),
  ).app.security.csp;
  const server = createServer(async (request, response) => {
    response.setHeader("content-security-policy", csp);
    const pathname = new URL(request.url || "/", "http://localhost").pathname;
    if (pathname === "/") {
      response.setHeader("content-type", "text/html; charset=utf-8");
      response.end(
        '<!doctype html><title>Source detection boundary</title><script type="module" src="/assets/harness.js"></script>',
      );
      return;
    }
    const file = resolve(output, `.${pathname}`),
      inside = relative(output, file);
    if (!inside || inside.startsWith("..")) {
      response.writeHead(404).end();
      return;
    }
    try {
      response.setHeader(
        "content-type",
        { ".js": "text/javascript", ".css": "text/css" }[extname(file)] ||
          "application/octet-stream",
      );
      response.end(await readFile(file));
    } catch {
      response.writeHead(404).end();
    }
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const evidence = {
    csp,
    errors: [],
    consoleErrors: [],
    violations: [],
    remote: [],
    results: {},
  };
  let browser;
  try {
    const runtime = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
    const { chromium } = await import(
      runtime ? pathToFileURL(resolve(runtime, "index.mjs")).href : "playwright"
    );
    browser = await chromium.launch({ headless: true, channel: "chrome" });
    evidence.browserVersion = browser.version();
    const page = await browser.newPage();
    page.on("pageerror", (error) => evidence.errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error")
        evidence.consoleErrors.push(message.text());
    });
    await page.exposeFunction("recordViolation", (event) =>
      evidence.violations.push(event),
    );
    await page.addInitScript(() =>
      document.addEventListener("securitypolicyviolation", (event) =>
        window.recordViolation({
          directive: event.violatedDirective,
          blocked: event.blockedURI,
        }),
      ),
    );
    await page.context().route("**/*", (route) => {
      const url = route.request().url();
      if (!url.startsWith(origin)) {
        evidence.remote.push(url);
        return route.abort();
      }
      return route.continue();
    });
    await page.goto(origin);
    await page.waitForFunction(() => window.sourceDetection);
    const run = (name, bytes, mode = "normal", mimeType) =>
      page.evaluate(
        ({ name, bytes, mode, mimeType }) =>
          window.sourceDetection.run(name, bytes, mode, mimeType),
        { name, bytes, mode, mimeType },
      );
    const correct = await run("actual.xlsx", xlsx);
    assert.equal(correct.status, "done");
    assert.equal(correct.detection.format, "xlsx");
    assert.equal(correct.detection.verified, true);
    assert.equal(correct.detection.container, "zip");
    assert.equal(correct.untouched, true);
    evidence.results.correct = correct;
    const misleading = await run(
      "false.docx",
      xlsx,
      "normal",
      "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    );
    assert.equal(misleading.detection.format, "xlsx");
    assert.equal(misleading.detection.verified, true);
    assert.ok(
      misleading.detection.warnings.includes("filename_container_mismatch"),
    );
    evidence.results.misleading = misleading;
    const fake = await run("not-an-office-file.xlsx", [
      ...new TextEncoder().encode("not an Office package"),
    ]);
    assert.equal(fake.detection.format, "unknown");
    assert.equal(fake.detection.verified, false);
    evidence.results.falseExtension = fake;
    const broken = await run(
      "broken.xlsx",
      [0x50, 0x4b, 0x03, 0x04, 1, 2, 3, 4],
    );
    assert.equal(broken.detection.format, "unknown");
    assert.equal(broken.detection.verified, false);
    assert.ok(
      broken.detection.warnings.includes("invalid_or_unsupported_archive"),
    );
    evidence.results.brokenZip = broken;
    for (const [name, bytes, format] of [
      ["reader.epub", epub, "epub"],
      ["reader.cbz", cbz, "image_archive"],
    ]) {
      const result = await run(name, bytes);
      assert.equal(result.detection.format, format);
      assert.equal(result.detection.verified, true);
      evidence.results[name] = result;
    }
    for (const mode of ["pre-aborted", "pending-cancel", "progress-cancel"]) {
      const result = await run("cancel.xlsx", xlsx, mode);
      assert.equal(result.code, "aborted");
      assert.equal(result.untouched, true);
      assert.equal(result.workers, mode === "pre-aborted" ? 0 : 1);
      if (mode === "progress-cancel")
        assert.deepEqual(result.phases, ["package-inspected"]);
      evidence.results[mode] = result;
    }
    const boundary = await page.evaluate(() =>
      window.sourceDetection.boundaries(),
    );
    assert.equal(boundary.sourceLimit, 64 * 1024 * 1024);
    assert.equal(boundary.importLimit, 32 * 1024 * 1024);
    assert.equal(boundary.length, 32 * 1024 * 1024 + 1);
    assert.equal(boundary.detection.format, "pdf");
    assert.equal(boundary.detection.verified, true);
    assert.equal(boundary.detectionWorkers, 1);
    assert.equal(boundary.imported.code, "limit_exceeded");
    assert.equal(boundary.importWorkers, 0);
    assert.equal(boundary.overBudget.code, "limit_exceeded");
    assert.equal(boundary.overBudgetWorkers, 0);
    evidence.results.boundaries = boundary;
    const unavailable = await page.evaluate(
      (bytes) => window.sourceDetection.noWorker(bytes),
      xlsx,
    );
    assert.equal(unavailable.code, "worker_unavailable");
    assert.equal(unavailable.workers, 0);
    evidence.results.unavailable = unavailable;
    const workers = await page.evaluate(() => window.sourceDetection.records());
    assert.ok(workers.length > 0);
    for (const worker of workers) {
      assert.equal(worker.url, `${origin}/assets/office-exchange-worker.js`);
      assert.equal(worker.terminated, 1);
    }
    evidence.workers = workers;
    assert.deepEqual(evidence.errors, []);
    assert.deepEqual(evidence.consoleErrors, []);
    assert.deepEqual(evidence.violations, []);
    assert.deepEqual(evidence.remote, []);
    evidence.passed = true;
  } finally {
    await writeFile(
      resolve(output, "evidence.json"),
      JSON.stringify(evidence, null, 2),
    );
    await browser?.close();
    await new Promise((done) => {
      server.close(done);
      server.closeAllConnections();
    });
  }
});
